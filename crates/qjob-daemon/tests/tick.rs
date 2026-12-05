//! The engine starts queued jobs: one plan per pass, on wake-ups and on a timer (design §7.3).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, Instant};

use common::engine_setup::{
    LIMIT, complete, current_user, deps, engine, engine_with, fake_dir, queued_job, reservation,
    running_job, running_job_on, stop, store_reservation, wait_finished,
};
use common::fake_supervisor::{Behavior, Live};
use common::logs::Logs;
use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_daemon::engine::{CgroupRoot, Engine, EngineHandle, Event, PassError};
use qjob_db::{
    JobRow, ReservationRow, delete_reservation, get_job, list_reservations, lock_resources,
    mark_cancelled_queued, queued_jobs, update_resources,
};
use qjob_supervisor::cgroup::Controllers;
use sqlx::PgPool;
use tokio::sync::oneshot;
use tracing::{Instrument, Level};

// Helpers

/// Sets the managed CPUs, GPU IDs and memory.
async fn configure(pool: &PgPool, total_cpus: u32, gpu_ids: &[u32], total_mem_mb: u32) {
    let mut tx = pool.begin().await.unwrap();
    let mut resources = lock_resources(&mut tx).await.unwrap();
    resources.total_cpus = total_cpus;
    resources.gpu_ids = gpu_ids.to_vec();
    resources.total_mem_mb = total_mem_mb;
    update_resources(&mut tx, &resources).await.unwrap();
    tx.commit().await.unwrap();
}

/// Submits a job asking for `cpus` CPUs and `gpus` GPUs.
async fn submit(pool: &PgPool, tmp: &Path, cpus: u32, gpus: u32) -> JobId {
    queued_job(pool, tmp, |job| {
        job.req_cpus = cpus;
        job.req_gpus = gpus;
    })
    .await
    .id
}

async fn row(pool: &PgPool, id: &JobId) -> JobRow {
    get_job(pool, id).await.unwrap().unwrap()
}

/// Waits until job `id` has left the queue.
async fn wait_started(pool: &PgPool, id: &JobId) -> JobRow {
    let deadline = Instant::now() + LIMIT;
    loop {
        let row = row(pool, id).await;
        if row.status != JobStatus::Queued {
            return row;
        }
        assert!(Instant::now() < deadline, "job {id} never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn cancel_queued(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    for job in queued_jobs(&mut *tx).await.unwrap() {
        mark_cancelled_queued(&mut tx, &job.id, Timestamp::now())
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

/// The fake supervisors of started jobs; each gets SIGTERM when dropped, also when a test fails.
#[derive(Default)]
struct Fakes(Vec<(JobId, Live)>);

impl Fakes {
    /// Adds the fakes of `ids` once they are ready.
    async fn add(&mut self, tmp: &Path, ids: &[JobId]) {
        for id in ids {
            let live = Live::wait(&fake_dir(tmp), id.as_str()).await;
            self.0.push((id.clone(), live));
        }
    }

    /// The fakes of `ids`.
    async fn of(tmp: &Path, ids: &[JobId]) -> Self {
        let mut fakes = Self::default();
        fakes.add(tmp, ids).await;
        fakes
    }

    /// Sends SIGTERM to each and waits for its job to end; the engine must run.
    async fn end(self, pool: &PgPool) {
        for (id, live) in self.0 {
            live.terminate();
            wait_finished(pool, &id).await;
        }
    }
}

/// Cancels the queued jobs, then runs the engine until the jobs of `fakes` have ended.
async fn wind_down(pool: &PgPool, engine: Engine, handle: &EngineHandle, fakes: Fakes) {
    cancel_queued(pool).await;
    let run = tokio::spawn(engine.run());
    fakes.end(pool).await;
    stop(handle, run).await;
}

/// `at` truncated to the microseconds the database keeps.
fn micros(at: Timestamp) -> Timestamp {
    at.round(
        TimestampRound::new()
            .smallest(Unit::Microsecond)
            .mode(RoundMode::Trunc),
    )
    .unwrap()
}

/// Warnings about skipping job `id`.
fn skip_warnings(logs: &Logs, id: &JobId) -> Vec<String> {
    let prefix = format!("Skipping job {id}");
    logs.at(Level::WARN)
        .into_iter()
        .filter(|message| message.starts_with(&prefix))
        .collect()
}

/// Number of scheduling passes logged.
fn passes(logs: &Logs) -> usize {
    logs.at(Level::DEBUG)
        .iter()
        .filter(|message| *message == "scheduling pass")
        .count()
}

// Planning and starting

#[sqlx::test(migrations = false)]
async fn queued_job_is_started(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let id = submit(&pool, tmp.path(), 2, 1).await;
    let before = micros(Timestamp::now());

    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let job = row(&pool, &id).await;
    assert_eq!(job.status, JobStatus::Running);
    assert_eq!(job.assigned_cpus, [0, 1]);
    assert_eq!(job.assigned_gpus, [0]);
    let started_at = job.started_at.expect("started_at is set");
    assert!(before <= started_at && started_at <= Timestamp::now());
    assert_eq!(engine.watched(), slice::from_ref(&id));
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn second_job_gets_other_ids(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let first = submit(&pool, tmp.path(), 2, 1).await;
    engine.tick().await.unwrap();
    let second = submit(&pool, tmp.path(), 2, 1).await;

    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let (first, second) = (row(&pool, &first).await, row(&pool, &second).await);
    assert_eq!(
        (first.status, first.assigned_cpus, first.assigned_gpus),
        (JobStatus::Running, vec![0, 1], vec![0])
    );
    assert_eq!(
        (second.status, second.assigned_cpus, second.assigned_gpus),
        (JobStatus::Running, vec![2, 3], vec![1])
    );
    let mut both = vec![first.id, second.id];
    both.sort_unstable();
    assert_eq!(engine.watched(), both);
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn max_workers_is_respected(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let mut deps = deps(&pool, tmp.path(), Behavior::UntilTerm);
    deps.max_workers = 1;
    let (mut engine, handle) = engine_with(deps);
    let ids = [
        submit(&pool, tmp.path(), 1, 0).await,
        submit(&pool, tmp.path(), 1, 0).await,
    ];

    engine.tick().await.unwrap();
    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let mut statuses = Vec::new();
    for id in &ids {
        statuses.push(row(&pool, id).await.status);
    }
    assert_eq!(statuses, [JobStatus::Running, JobStatus::Queued]);
    assert_eq!(engine.watched(), slice::from_ref(&ids[0]));
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn unsatisfiable_job_is_skipped_once(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let id = submit(&pool, tmp.path(), 100, 0).await;
    let logs = Logs::default();

    for _ in 0..3 {
        engine.tick().instrument(logs.span()).await.unwrap();
    }

    assert_eq!(
        skip_warnings(&logs, &id),
        [format!(
            "Skipping job {id} (user={} name=train): it requests cpus=100 gpus=0 mem=512MB, \
             which the current resource configuration can never satisfy (largest block of \
             consecutive GPU IDs: 2). It stays queued until the configuration changes.",
            current_user()
        )]
    );

    configure(&pool, 4, &[0, 2], 8192).await;
    for _ in 0..2 {
        engine.tick().instrument(logs.span()).await.unwrap();
    }

    let warnings = skip_warnings(&logs, &id);
    assert_eq!(warnings.len(), 2, "{warnings:#?}");
    assert!(
        warnings[1].contains("largest block of consecutive GPU IDs: 1"),
        "{}",
        warnings[1]
    );
    assert_eq!(row(&pool, &id).await.status, JobStatus::Queued);
    assert_eq!(engine.watched(), Vec::<JobId>::new());
}

#[sqlx::test(migrations = false)]
async fn shrunk_resources_do_not_panic(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    // Holds CPUs 0-1 and GPUs 1 and 3; GPU 1 leaves the managed set below.
    let holder = running_job(&pool, tmp.path(), |_| {}).await;
    configure(&pool, 4, &[0], 8192).await;
    let id = submit(&pool, tmp.path(), 1, 1).await;

    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let job = row(&pool, &id).await;
    assert_eq!(job.status, JobStatus::Running);
    assert_eq!(job.assigned_gpus, [0]);
    assert_eq!(job.assigned_cpus, [2]);
    assert_eq!(row(&pool, &holder.id).await.status, JobStatus::Running);
    wind_down(&pool, engine, &handle, fakes).await;
}

/// Waits until a session of this test's database waits for a lock.
async fn wait_for_lock_waiter(pool: &PgPool) {
    let deadline = Instant::now() + LIMIT;
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        assert!(Instant::now() < deadline, "nothing waits for a lock");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[sqlx::test(migrations = false)]
async fn start_time_is_taken_after_the_queue_is_read(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let mut blocker = pool.begin().await.unwrap();
    lock_resources(&mut blocker).await.unwrap();

    // The pass waits for the resource row while a job is submitted.
    let (passed, id) = tokio::join!(engine.tick(), async {
        wait_for_lock_waiter(&pool).await;
        let id = submit(&pool, tmp.path(), 1, 0).await;
        blocker.commit().await.unwrap();
        id
    });
    passed.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let job = row(&pool, &id).await;
    assert_eq!(job.status, JobStatus::Running);
    let started_at = job.started_at.expect("started_at is set");
    assert!(
        started_at >= job.submitted_at,
        "started {started_at}, submitted {}",
        job.submitted_at
    );
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn failed_launch_does_not_stop_the_others(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let unknown_user = queued_job(&pool, tmp.path(), |job| {
        job.username = "no-such-user-for-qjob-tests".into();
        job.req_gpus = 1;
        job.priority = 90;
    })
    .await
    .id;
    let good = queued_job(&pool, tmp.path(), |job| {
        job.req_gpus = 1;
        job.priority = 10;
    })
    .await
    .id;

    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let failed = row(&pool, &unknown_user).await;
    assert_eq!(failed.status, JobStatus::Failed);
    assert_eq!(failed.fail_reason, Some(FailReason::Spawn));
    // Its block stayed reserved for the rest of the pass.
    assert_eq!(failed.assigned_gpus, [0]);
    let started = row(&pool, &good).await;
    assert_eq!(started.status, JobStatus::Running);
    assert_eq!(started.assigned_gpus, [1]);
    assert_eq!(engine.watched(), slice::from_ref(&good));
    wind_down(&pool, engine, &handle, fakes).await;
}

// Reservations

/// A user without an account on the host: the engine cannot launch their jobs.
const OTHER: &str = "no-such-user-for-qjob-tests";

/// Every reservation, oldest first.
async fn reservations(pool: &PgPool) -> Vec<ReservationRow> {
    list_reservations(pool).await.unwrap()
}

/// The only reservation.
async fn only_reservation(pool: &PgPool) -> ReservationRow {
    let [only] = reservations(pool).await.try_into().unwrap();
    only
}

/// One second ago.
fn past() -> Timestamp {
    Timestamp::now() - SignedDuration::from_secs(1)
}

#[sqlx::test(migrations = false)]
async fn a_member_job_runs_only_on_the_reserved_ids(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let lab = reservation(&pool, |_| {}).await;
    let id = submit(&pool, tmp.path(), 2, 1).await;

    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let job = row(&pool, &id).await;
    assert_eq!(
        (job.status, job.reservation_id),
        (JobStatus::Running, Some(lab.id))
    );
    assert!(matches!(job.assigned_gpus[..], [2 | 3]), "{job:?}");
    assert_eq!(job.assigned_cpus.len(), 2);
    assert!(
        job.assigned_cpus.iter().all(|cpu| (4..8).contains(cpu)),
        "{job:?}"
    );
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn another_users_job_stays_out_of_the_reservation(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    reservation(&pool, |_| {}).await;
    // The shared GPUs 0 and 1 are taken; the reserved 2 and 3 are free.
    running_job_on(&pool, tmp.path(), &[0, 1], &[0, 1], None, |job| {
        job.username = OTHER.into();
    })
    .await;
    let id = queued_job(&pool, tmp.path(), |job| {
        job.username = OTHER.into();
        job.req_gpus = 1;
    })
    .await
    .id;

    engine.tick().await.unwrap();

    assert_eq!(row(&pool, &id).await.status, JobStatus::Queued);
    assert_eq!(engine.watched(), Vec::<JobId>::new());
}

#[sqlx::test(migrations = false)]
async fn a_pending_reservation_activates_when_the_blocker_ends(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let blocker = running_job_on(&pool, tmp.path(), &[0, 1], &[2], None, |job| {
        job.username = OTHER.into();
    })
    .await;
    let lab = reservation(&pool, |new| new.active = false).await;
    let id = submit(&pool, tmp.path(), 2, 1).await;

    engine.tick().await.unwrap();

    let pending = only_reservation(&pool).await;
    assert_eq!((pending.active, pending.activated_at), (false, None));
    // Neither the free GPU 3 of the reservation nor the shared GPUs take it.
    assert_eq!(row(&pool, &id).await.status, JobStatus::Queued);
    assert_eq!(engine.watched(), Vec::<JobId>::new());

    complete(&pool, &blocker.id).await;
    let before = micros(Timestamp::now());
    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let active = only_reservation(&pool).await;
    assert!(active.active);
    let activated_at = active.activated_at.expect("activated_at is set");
    assert!(before <= activated_at && activated_at <= Timestamp::now());
    let job = row(&pool, &id).await;
    assert_eq!(
        (job.status, job.reservation_id),
        (JobStatus::Running, Some(lab.id))
    );
    assert!(matches!(job.assigned_gpus[..], [2 | 3]), "{job:?}");
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn a_for_reservation_gets_its_deadline_on_activation(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    reservation(&pool, |new| {
        new.active = false;
        new.duration_sec = Some(3600);
    })
    .await;
    let before = micros(Timestamp::now());

    engine.tick().await.unwrap();

    let lab = only_reservation(&pool).await;
    assert!(lab.active);
    let activated_at = lab.activated_at.expect("activated_at is set");
    assert!(before <= activated_at && activated_at <= Timestamp::now());
    assert_eq!(
        lab.expires_at,
        Some(activated_at + SignedDuration::from_secs(3600))
    );
    assert_eq!(lab.duration_sec, None);
}

#[sqlx::test(migrations = false)]
async fn an_expired_reservation_releases_its_queue_and_keeps_its_jobs(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let lab = reservation(&pool, |new| {
        new.expires_at = Some(Timestamp::now() + SignedDuration::from_hours(1));
    })
    .await;
    let inside = submit(&pool, tmp.path(), 2, 1).await;
    engine.tick().await.unwrap();
    // It waits for the reserved GPU the first job holds.
    let waiting = submit(&pool, tmp.path(), 2, 2).await;
    engine.tick().await.unwrap();
    assert_eq!(row(&pool, &inside).await.reservation_id, Some(lab.id));
    assert_eq!(row(&pool, &waiting).await.status, JobStatus::Queued);

    store_reservation(
        &pool,
        &ReservationRow {
            expires_at: Some(past()),
            ..lab
        },
    )
    .await;
    engine.tick().await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    assert_eq!(reservations(&pool).await, Vec::<ReservationRow>::new());
    let inside = row(&pool, &inside).await;
    assert_eq!(
        (inside.status, inside.reservation_id),
        (JobStatus::Running, None)
    );
    let started = row(&pool, &waiting).await;
    assert_eq!(
        (started.status, started.reservation_id),
        (JobStatus::Running, None)
    );
    assert_eq!(started.assigned_gpus.len(), 2);
    assert!(
        started
            .assigned_gpus
            .iter()
            .all(|gpu| !inside.assigned_gpus.contains(gpu)),
        "{started:?}"
    );
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn a_pending_reservation_past_its_deadline_is_removed_not_activated(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    // Nothing blocks it: only its deadline keeps it from becoming active.
    reservation(&pool, |new| {
        new.active = false;
        new.expires_at = Some(past());
    })
    .await;
    let id = submit(&pool, tmp.path(), 2, 1).await;
    let logs = Logs::default();

    engine.tick().instrument(logs.span()).await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    assert_eq!(reservations(&pool).await, Vec::<ReservationRow>::new());
    let infos = logs.at(Level::INFO);
    let logged = |prefix| infos.iter().any(|message| message.starts_with(prefix));
    assert!(logged("removed the reservation"), "{infos:#?}");
    assert!(!logged("activated the reservation"), "{infos:#?}");
    // Its member's job starts in the shared pool, as on a node without reservations.
    let job = row(&pool, &id).await;
    assert_eq!(
        (job.status, job.reservation_id, job.assigned_gpus),
        (JobStatus::Running, None, vec![0])
    );
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn an_oversized_member_job_is_skipped_and_starts_after_release(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    // Queued before the reservation of 2 GPUs was made.
    let large = submit(&pool, tmp.path(), 2, 3).await;
    let lab = reservation(&pool, |_| {}).await;
    let small = submit(&pool, tmp.path(), 1, 0).await;
    let logs = Logs::default();

    for _ in 0..2 {
        engine.tick().instrument(logs.span()).await.unwrap();
    }

    let small = row(&pool, &small).await;
    assert_eq!(
        (small.status, small.reservation_id),
        (JobStatus::Running, Some(lab.id))
    );
    assert_eq!(row(&pool, &large).await.status, JobStatus::Queued);
    assert_eq!(
        skip_warnings(&logs, &large),
        [format!(
            "Skipping job {large} (user={} name=train): it requests cpus=2 gpus=3 mem=512MB, \
             which the current resource configuration can never satisfy (largest block of \
             consecutive GPU IDs: 4). It stays queued until the configuration changes. It \
             belongs to reservation lab, which it does not fit (cpus=4 largest block of \
             consecutive GPU IDs: 2 mem=4096MB).",
            current_user()
        )]
    );

    let mut tx = pool.begin().await.unwrap();
    lock_resources(&mut tx).await.unwrap();
    assert!(delete_reservation(&mut tx, lab.id).await.unwrap());
    tx.commit().await.unwrap();
    engine.tick().instrument(logs.span()).await.unwrap();

    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    let large = row(&pool, &large).await;
    assert_eq!(
        (large.status, large.reservation_id),
        (JobStatus::Running, None)
    );
    assert_eq!(large.assigned_gpus.len(), 3);
    assert_eq!(skip_warnings(&logs, &large.id).len(), 1);
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn a_job_too_large_for_the_shared_pool_is_warned_again_when_a_reservation_activates(
    pool: PgPool,
) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let blocker = running_job_on(&pool, tmp.path(), &[4], &[2], None, |_| {}).await;
    reservation(&pool, |new| {
        new.members = vec![OTHER.into()];
        new.active = false;
    })
    .await;
    let id = submit(&pool, tmp.path(), 2, 3).await;
    let logs = Logs::default();

    for _ in 0..2 {
        engine.tick().instrument(logs.span()).await.unwrap();
    }
    complete(&pool, &blocker.id).await;
    for _ in 0..2 {
        engine.tick().instrument(logs.span()).await.unwrap();
    }

    assert!(only_reservation(&pool).await.active);
    let warning = format!(
        "Skipping job {id} (user={} name=train): it requests cpus=2 gpus=3 mem=512MB, which the \
         current resource configuration can never satisfy (largest block of consecutive GPU \
         IDs: 4). It stays queued until the configuration changes. It belongs to the shared \
         pool, which it does not fit as the reservations leave it now (cpus=4 largest block of \
         consecutive GPU IDs: 2 mem=4096MB).",
        current_user()
    );
    assert_eq!(skip_warnings(&logs, &id), [warning.clone(), warning]);
    assert_eq!(row(&pool, &id).await.status, JobStatus::Queued);
}

#[sqlx::test(migrations = false)]
async fn jobs_of_an_expired_reservation_count_in_the_shared_pool_at_once(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 8, &[0, 1, 2, 3], 8192).await;
    let (mut engine, _handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let ended = reservation(&pool, |new| {
        new.name = "ended".into();
        new.gpu_ids = vec![0];
        new.cpu_ids = vec![0];
        new.expires_at = Some(past());
    })
    .await;
    let inside = running_job_on(&pool, tmp.path(), &[0], &[0], Some(ended.id), |job| {
        job.req_mem_mb = 4096;
    })
    .await;
    running_job_on(&pool, tmp.path(), &[1], &[1], None, |job| {
        job.username = OTHER.into();
        job.req_mem_mb = 1024;
    })
    .await;
    // It waits for the shared pool's jobs to free memory.
    reservation(&pool, |new| {
        new.members = vec![OTHER.into()];
        new.active = false;
    })
    .await;
    let id = queued_job(&pool, tmp.path(), |job| {
        job.req_cpus = 1;
        job.req_gpus = 0;
        job.req_mem_mb = 1024;
    })
    .await
    .id;

    engine.tick().await.unwrap();

    // The shared pool's jobs now hold 4096 + 1024 MB: 1024 MB more than the 8192 MB less `lab`.
    let lab = only_reservation(&pool).await;
    assert_eq!((lab.name.as_str(), lab.active), ("lab", false));
    assert_eq!(row(&pool, &inside.id).await.reservation_id, None);
    // Of the shared pool's 4096 MB, none is left; CPUs 2 and 3 are.
    assert_eq!(row(&pool, &id).await.status, JobStatus::Queued);
    assert_eq!(engine.watched(), Vec::<JobId>::new());
}

// Host failures

/// A directory standing in for a job cgroup that can take jobs.
fn ready_cgroup(tmp: &Path) -> PathBuf {
    let root = tmp.join("cgroup");
    for group in ["supervisor", "holder"] {
        fs::create_dir_all(root.join(group)).unwrap();
    }
    fs::write(root.join("supervisor/cgroup.procs"), "").unwrap();
    fs::write(root.join("holder/cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
    root
}

fn fatal(result: Result<(), PassError>) -> String {
    match result {
        Err(PassError::Fatal(error)) => format!("{error:#}"),
        other => panic!("expected a fatal error, got {other:?}"),
    }
}

/// Asserts that job `id` is queued as submitted, with nothing of it in the state directory.
async fn assert_queued(pool: &PgPool, tmp: &Path, id: &JobId) {
    let job = row(pool, id).await;
    assert_eq!(job.status, JobStatus::Queued);
    assert_eq!((job.assigned_cpus, job.assigned_gpus), (vec![], vec![]));
    assert_eq!(job.started_at, None);
    assert_eq!((job.log_stdout, job.log_stderr), (None, None));
    assert!(!tmp.join("state/jobs").join(id.as_str()).exists());
}

#[sqlx::test(migrations = false)]
async fn unusable_job_cgroup_starts_nothing(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let root = ready_cgroup(tmp.path());
    let mut deps = deps(&pool, tmp.path(), Behavior::UntilTerm);
    deps.cgroup = Some(CgroupRoot {
        path: root.clone(),
        controllers: Controllers {
            cpuset: false,
            memory: false,
        },
    });
    let (mut engine, handle) = engine_with(deps);
    let ids = [
        submit(&pool, tmp.path(), 1, 0).await,
        submit(&pool, tmp.path(), 1, 0).await,
    ];
    let events = root.join("holder/cgroup.events");
    let procs = root.join("supervisor/cgroup.procs");

    fs::write(&events, "populated 0\nfrozen 0\n").unwrap();
    let error = fatal(engine.tick().await);
    assert!(error.contains(events.to_str().unwrap()), "{error}");
    fs::write(&events, "populated 1\nfrozen 0\n").unwrap();
    fs::remove_file(&procs).unwrap();
    let error = fatal(engine.tick().await);
    assert!(error.contains(procs.to_str().unwrap()), "{error}");
    fs::remove_dir_all(&root).unwrap();
    fatal(engine.tick().await);

    for id in &ids {
        assert_queued(&pool, tmp.path(), id).await;
    }
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert_eq!(fs::read_dir(fake_dir(tmp.path())).unwrap().count(), 1);

    ready_cgroup(tmp.path());
    engine.tick().await.unwrap();
    let fakes = Fakes::of(tmp.path(), &ids).await;
    for id in &ids {
        assert_eq!(row(&pool, id).await.status, JobStatus::Running);
    }
    wind_down(&pool, engine, &handle, fakes).await;
}

#[sqlx::test(migrations = false)]
async fn an_empty_pass_does_not_look_at_the_job_cgroup(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut deps = deps(&pool, tmp.path(), Behavior::UntilTerm);
    deps.cgroup = Some(CgroupRoot {
        path: tmp.path().join("no-such-cgroup"),
        controllers: Controllers {
            cpuset: false,
            memory: false,
        },
    });
    let (mut engine, _handle) = engine_with(deps);

    engine.tick().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn unusable_job_cgroup_ends_the_engine(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut deps = deps(&pool, tmp.path(), Behavior::UntilTerm);
    deps.cgroup = Some(CgroupRoot {
        path: tmp.path().join("no-such-cgroup"),
        controllers: Controllers {
            cpuset: false,
            memory: false,
        },
    });
    let (engine, handle) = engine_with(deps);
    let id = submit(&pool, tmp.path(), 1, 0).await;

    let run = tokio::spawn(engine.run());
    handle.wake();
    let ended = tokio::time::timeout(LIMIT, run)
        .await
        .expect("the engine kept running")
        .unwrap();

    let error = format!(
        "{:#}",
        ended.expect_err("the engine ended without an error")
    );
    assert!(error.contains("no-such-cgroup"), "{error}");
    assert_queued(&pool, tmp.path(), &id).await;
}

#[sqlx::test(migrations = false)]
async fn failed_supervisor_start_returns_the_pass_to_the_queue(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let mut deps = deps(&pool, tmp.path(), Behavior::UntilTerm);
    let missing = tmp.path().join("no-such-supervisor");
    deps.supervisor_cmd = vec![missing.clone().into_os_string()];
    let (mut engine, _handle) = engine_with(deps);
    let ids = [
        submit(&pool, tmp.path(), 1, 1).await,
        submit(&pool, tmp.path(), 1, 1).await,
    ];

    let error = fatal(engine.tick().await);

    assert!(error.contains("starting the supervisor"), "{error}");
    for id in &ids {
        assert_queued(&pool, tmp.path(), id).await;
    }
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    let jobs = fs::read_dir(tmp.path().join("state/jobs")).unwrap().count();
    assert_eq!(jobs, 0);
}

#[sqlx::test(migrations = false)]
async fn a_job_that_cannot_start_fails_alone(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[], 8192).await;
    let (engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let broken = queued_job(&pool, tmp.path(), |job| {
        job.username = "no-such-user-for-qjob-tests".into();
        job.req_cpus = 4;
        job.req_gpus = 0;
        job.priority = 90;
    })
    .await
    .id;
    let behind = queued_job(&pool, tmp.path(), |job| {
        job.req_cpus = 4;
        job.req_gpus = 0;
        job.priority = 10;
    })
    .await
    .id;

    let run = tokio::spawn(engine.run());
    handle.wake();
    // Both need every CPU: the second starts only after the first has ended.
    let started = wait_started(&pool, &behind).await;
    let fakes = Fakes::of(tmp.path(), slice::from_ref(&behind)).await;

    assert_eq!(started.status, JobStatus::Running);
    let failed = row(&pool, &broken).await;
    assert_eq!(
        (failed.status, failed.fail_reason),
        (JobStatus::Failed, Some(FailReason::Spawn))
    );
    assert!(!tmp.path().join("state/jobs").join(broken.as_str()).exists());
    fakes.end(&pool).await;
    stop(&handle, run).await;
}

// The event loop

#[sqlx::test(migrations = false)]
async fn wake_event_runs_a_tick(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let run = tokio::spawn(engine.run());
    let id = submit(&pool, tmp.path(), 2, 1).await;

    handle.wake();

    let job = wait_started(&pool, &id).await;
    let fakes = Fakes::of(tmp.path(), slice::from_ref(&id)).await;
    assert_eq!(job.status, JobStatus::Running);
    assert_eq!(job.assigned_gpus, [0]);
    fakes.end(&pool).await;
    stop(&handle, run).await;
}

#[sqlx::test(migrations = false)]
async fn supervisor_exit_frees_resources(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let first = submit(&pool, tmp.path(), 4, 2).await;
    let second = submit(&pool, tmp.path(), 1, 1).await;
    engine.tick().await.unwrap();
    let fakes = Fakes::of(tmp.path(), &engine.watched()).await;
    assert_eq!(row(&pool, &first).await.status, JobStatus::Running);
    assert_eq!(row(&pool, &second).await.status, JobStatus::Queued);
    let run = tokio::spawn(engine.run());

    fakes.end(&pool).await;

    let job = wait_started(&pool, &second).await;
    let fakes = Fakes::of(tmp.path(), slice::from_ref(&second)).await;
    assert_eq!(job.status, JobStatus::Running);
    assert_eq!((job.assigned_cpus, job.assigned_gpus), (vec![0], vec![0]));
    fakes.end(&pool).await;
    stop(&handle, run).await;
}

#[sqlx::test(migrations = false)]
async fn queued_wakes_cost_one_pass(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let (mut engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    let cancelled = submit(&pool, tmp.path(), 1, 0).await;
    engine.tick().await.unwrap();
    let mut fakes = Fakes::of(tmp.path(), slice::from_ref(&cancelled)).await;
    let waiting = submit(&pool, tmp.path(), 1, 0).await;
    let logs = Logs::default();

    // All queued before the engine reads the first one; Shutdown comes last.
    let (reply, answered) = oneshot::channel();
    handle.wake();
    handle.wake();
    handle.cancel(cancelled.clone());
    handle.wake();
    handle.wake();
    handle.send(Event::Shutdown(reply));
    let run = tokio::spawn(engine.run().instrument(logs.span()));
    tokio::time::timeout(LIMIT, answered)
        .await
        .expect("the engine did not stop")
        .unwrap();
    tokio::time::timeout(LIMIT, run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(row(&pool, &waiting).await.status, JobStatus::Running);
    fakes.add(tmp.path(), slice::from_ref(&waiting)).await;
    assert_eq!(passes(&logs), 1);
    let [(_, cancelled), (_, waiting)] = fakes.0.as_slice() else {
        panic!("two fakes expected");
    };
    // The cancellation queued among the wakes was still delivered.
    cancelled.exited().await;
    // The engine has stopped: nothing records the end of the other job.
    waiting.terminate();
    waiting.exited().await;
}

#[sqlx::test(migrations = false)]
async fn timer_ticks_until_shutdown(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[0, 1], 8192).await;
    let interval = Duration::from_millis(300);
    let mut deps = deps(&pool, tmp.path(), Behavior::UntilTerm);
    deps.poll_interval = interval;
    let (engine, handle) = engine_with(deps);
    let first = submit(&pool, tmp.path(), 1, 0).await;

    let started = Instant::now();
    let run = tokio::spawn(engine.run());
    wait_started(&pool, &first).await;
    let elapsed = started.elapsed();
    let mut fakes = Fakes::of(tmp.path(), slice::from_ref(&first)).await;
    assert!(elapsed >= interval, "{elapsed:?}");
    // Nothing sends a wake-up: only the next periodic pass can start it.
    let second = submit(&pool, tmp.path(), 1, 0).await;
    wait_started(&pool, &second).await;
    fakes.add(tmp.path(), slice::from_ref(&second)).await;

    fakes.end(&pool).await;
    stop(&handle, run).await;
}

#[sqlx::test(migrations = false)]
async fn zero_poll_interval_is_raised(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut deps = deps(&pool, tmp.path(), Behavior::UntilTerm);
    deps.poll_interval = Duration::ZERO;
    let (engine, handle) = engine_with(deps);
    let run = tokio::spawn(engine.run());
    let id = submit(&pool, tmp.path(), 1, 0).await;

    // Nothing sends a wake-up: only a periodic pass can start it.
    wait_started(&pool, &id).await;

    let fakes = Fakes::of(tmp.path(), slice::from_ref(&id)).await;
    fakes.end(&pool).await;
    stop(&handle, run).await;
}
