//! The engine starts queued jobs: one plan per pass, on wake-ups and on a timer (design §7.3).

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::slice;
use std::time::{Duration, Instant};

use common::engine_setup::{
    LIMIT, current_user, deps, engine, engine_with, fake_dir, queued_job, running_job, stop,
    wait_finished,
};
use common::fake_supervisor::{Behavior, Live};
use common::logs::Logs;
use jiff::{RoundMode, Timestamp, TimestampRound, Unit};
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_daemon::engine::{CgroupRoot, Engine, EngineHandle, Event, PassError};
use qjob_db::{
    JobRow, get_job, lock_resources, mark_cancelled_queued, queued_jobs, update_resources,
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
async fn a_job_whose_spec_cannot_be_written_fails_alone(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    configure(&pool, 4, &[], 8192).await;
    let (engine, handle) = engine(&pool, tmp.path(), Behavior::UntilTerm);
    // Replaced after the submission by a link to a name that is not UTF-8, so the log paths,
    // which are resolved at launch, are not either.
    let target = tmp.path().join(OsStr::from_bytes(b"\xff.sh"));
    fs::write(&target, "exit 0\n").unwrap();
    let link = tmp.path().join("run.sh");
    symlink(&target, &link).unwrap();
    let broken = queued_job(&pool, tmp.path(), |job| {
        job.script_path = link.to_str().unwrap().into();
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
