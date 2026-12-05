//! Queries for tokens, resources and jobs against a throwaway database.

use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_core::reservation::ReservationMode;
use qjob_db::{
    Finalization, JobCounts, JobFilter, JobRow, JobSort, NewJob, NewReservation, ResourceRow,
    active_jobs, count_jobs, delete_reservation, finalize_job, get_job, get_resources, insert_job,
    insert_reservation, insert_token, list_jobs, list_reservations, lock_job, lock_resources,
    mark_cancelled_queued, mark_cancelling, mark_running, migrate, queued_jobs, requeue_job,
    set_log_paths, update_reservation, update_resources, user_for_token_hash,
};
use sqlx::PgPool;

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn new_job(user: &str) -> NewJob {
    NewJob {
        id: JobId::generate(),
        username: user.to_owned(),
        name: None,
        script_path: "/tmp/job.sh".to_owned(),
        workdir: None,
        req_cpus: 1,
        req_gpus: 0,
        req_mem_mb: 512,
        walltime_sec: None,
        priority: 50,
        log_stdout: None,
        log_stderr: None,
    }
}

async fn insert(pool: &PgPool, job: NewJob) -> JobRow {
    insert_job(pool, &job).await.unwrap()
}

/// Inserts a job and forces its status and timestamps, bypassing the state machine.
async fn seed(
    pool: &PgPool,
    user: &str,
    priority: u8,
    status: JobStatus,
    submitted: &str,
    started: Option<&str>,
    finished: Option<&str>,
) -> JobId {
    let mut job = new_job(user);
    job.priority = priority;
    let id = insert(pool, job).await.id;
    sqlx::query(
        "UPDATE qjob.jobs SET status = $2, submitted_at = $3::timestamptz, \
         started_at = $4::timestamptz, finished_at = $5::timestamptz WHERE id = $1",
    )
    .bind(id.as_str())
    .bind(status.as_str())
    .bind(submitted)
    .bind(started)
    .bind(finished)
    .execute(pool)
    .await
    .unwrap();
    id
}

fn filter(sort: JobSort) -> JobFilter {
    JobFilter {
        user: None,
        states: None,
        since: None,
        sort,
        limit: 100,
        offset: 0,
    }
}

async fn ids(pool: &PgPool, f: &JobFilter) -> Vec<JobId> {
    list_jobs(pool, f)
        .await
        .unwrap()
        .0
        .into_iter()
        .map(|j| j.id)
        .collect()
}

#[sqlx::test(migrations = false)]
async fn insert_job_round_trips_all_fields(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let new = NewJob {
        id: JobId::generate(),
        username: "alice".to_owned(),
        name: Some("test-job".to_owned()),
        script_path: "/home/user/train.sh".to_owned(),
        workdir: Some("/home/user".to_owned()),
        req_cpus: 4,
        req_gpus: 1,
        req_mem_mb: 8192,
        walltime_sec: Some(3600),
        priority: 80,
        log_stdout: Some("/logs/out".to_owned()),
        log_stderr: Some("/logs/err".to_owned()),
    };
    let inserted = insert_job(&pool, &new).await.unwrap();
    let got = get_job(&pool, &new.id).await.unwrap().unwrap();
    for job in [&inserted, &got] {
        assert_eq!(job.id, new.id);
        assert_eq!(job.username, "alice");
        assert_eq!(job.name.as_deref(), Some("test-job"));
        assert_eq!(job.script_path, "/home/user/train.sh");
        assert_eq!(job.workdir.as_deref(), Some("/home/user"));
        assert_eq!((job.req_cpus, job.req_gpus, job.req_mem_mb), (4, 1, 8192));
        assert_eq!(job.walltime_sec, Some(3600));
        assert_eq!(job.priority, 80);
        assert_eq!(job.log_stdout.as_deref(), Some("/logs/out"));
        assert_eq!(job.log_stderr.as_deref(), Some("/logs/err"));
        assert_eq!(job.status, JobStatus::Queued);
        assert_eq!(job.fail_reason, None);
        assert_eq!(job.started_at, None);
        assert_eq!(job.finished_at, None);
        assert_eq!(job.exit_code, None);
        assert_eq!(job.peak_mem_mb, None);
        assert!(job.assigned_cpus.is_empty() && job.assigned_gpus.is_empty());
    }
    assert_eq!(inserted.submitted_at, got.submitted_at);
    assert!(got.submitted_at > ts("2020-01-01T00:00:00Z"));
}

#[sqlx::test(migrations = false)]
async fn insert_job_keeps_optional_fields_empty(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let job = insert(&pool, new_job("bob")).await;
    assert_eq!(job.name, None);
    assert_eq!(job.walltime_sec, None);
    assert_eq!(job.workdir, None);
}

#[sqlx::test(migrations = false)]
async fn get_job_returns_none_for_unknown_id(pool: PgPool) {
    migrate(&pool).await.unwrap();
    assert!(get_job(&pool, &JobId::generate()).await.unwrap().is_none());
}

#[sqlx::test(migrations = false)]
async fn mark_running_stores_assignment_in_order_once(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let id = insert(&pool, new_job("alice")).await.id;
    let started = ts("2026-01-02T03:04:05Z");
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &id, &[3, 1], &[0], started, None)
            .await
            .unwrap()
    );
    assert!(
        !mark_running(&mut tx, &id, &[5], &[], started, None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let job = get_job(&pool, &id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Running);
    assert_eq!(job.assigned_cpus, vec![3, 1]);
    assert_eq!(job.assigned_gpus, vec![0]);
    assert_eq!(job.started_at, Some(started));
}

#[sqlx::test(migrations = false)]
async fn mark_cancelling_only_affects_running(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let queued = insert(&pool, new_job("a")).await.id;
    let running = seed(
        &pool,
        "a",
        50,
        JobStatus::Running,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let mut tx = pool.begin().await.unwrap();
    assert!(!mark_cancelling(&mut tx, &queued).await.unwrap());
    assert!(mark_cancelling(&mut tx, &running).await.unwrap());
    assert!(!mark_cancelling(&mut tx, &running).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(
        get_job(&pool, &queued).await.unwrap().unwrap().status,
        JobStatus::Queued
    );
    assert_eq!(
        get_job(&pool, &running).await.unwrap().unwrap().status,
        JobStatus::Cancelling
    );
}

#[sqlx::test(migrations = false)]
async fn mark_cancelled_queued_only_affects_queued(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let queued = insert(&pool, new_job("a")).await.id;
    let running = seed(
        &pool,
        "a",
        50,
        JobStatus::Running,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let now = ts("2026-02-03T04:05:06Z");
    let mut tx = pool.begin().await.unwrap();
    assert!(!mark_cancelled_queued(&mut tx, &running, now).await.unwrap());
    assert!(mark_cancelled_queued(&mut tx, &queued, now).await.unwrap());
    assert!(!mark_cancelled_queued(&mut tx, &queued, now).await.unwrap());
    tx.commit().await.unwrap();
    let job = get_job(&pool, &queued).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Cancelled);
    assert_eq!(job.finished_at, Some(now));
    let job = get_job(&pool, &running).await.unwrap().unwrap();
    assert_eq!((job.status, job.finished_at), (JobStatus::Running, None));
}

#[sqlx::test(migrations = false)]
async fn requeue_job_undoes_the_start_of_a_running_job_only(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let mut job = new_job("a");
    job.log_stdout = Some("/logs/submitted.out".to_owned());
    let queued = insert(&pool, job).await;
    let mut tx = pool.begin().await.unwrap();
    let started = ts("2026-01-02T03:04:05Z");
    assert!(
        mark_running(&mut tx, &queued.id, &[3, 1], &[0], started, None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    set_log_paths(&pool, &queued.id, "/logs/a.out", "/logs/a.err")
        .await
        .unwrap();
    let (stdout, stderr) = (queued.log_stdout.as_deref(), queued.log_stderr.as_deref());

    assert!(
        requeue_job(&pool, &queued.id, stdout, stderr)
            .await
            .unwrap()
    );
    let requeued = get_job(&pool, &queued.id).await.unwrap().unwrap();
    assert_eq!(format!("{requeued:?}"), format!("{queued:?}"));
    assert!(
        !requeue_job(&pool, &queued.id, stdout, stderr)
            .await
            .unwrap()
    );

    for status in [
        JobStatus::Cancelling,
        JobStatus::Done,
        JobStatus::Failed,
        JobStatus::Cancelled,
    ] {
        let id = seed(&pool, "a", 50, status, "2026-01-01T00:00:00Z", None, None).await;
        let before = get_job(&pool, &id).await.unwrap().unwrap();
        assert!(
            !requeue_job(&pool, &id, None, None).await.unwrap(),
            "{status:?}"
        );
        let after = get_job(&pool, &id).await.unwrap().unwrap();
        assert_eq!(format!("{before:?}"), format!("{after:?}"));
    }
}

fn failure() -> Finalization {
    Finalization {
        status: JobStatus::Failed,
        fail_reason: Some(FailReason::Oom),
        exit_code: Some(137),
        finished_at: ts("2026-03-04T05:06:07Z"),
        peak_mem_mb: Some(2048),
    }
}

#[sqlx::test(migrations = false)]
async fn finalize_job_affects_only_running_and_cancelling(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let fin = failure();
    for status in [
        JobStatus::Queued,
        JobStatus::Done,
        JobStatus::Failed,
        JobStatus::Cancelled,
    ] {
        let id = seed(&pool, "a", 50, status, "2026-01-01T00:00:00Z", None, None).await;
        let before = get_job(&pool, &id).await.unwrap().unwrap();
        assert!(!finalize_job(&pool, &id, &fin).await.unwrap(), "{status:?}");
        let after = get_job(&pool, &id).await.unwrap().unwrap();
        assert_eq!(format!("{before:?}"), format!("{after:?}"));
    }
    for status in [JobStatus::Running, JobStatus::Cancelling] {
        let id = seed(&pool, "a", 50, status, "2026-01-01T00:00:00Z", None, None).await;
        assert!(finalize_job(&pool, &id, &fin).await.unwrap(), "{status:?}");
        let job = get_job(&pool, &id).await.unwrap().unwrap();
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(job.fail_reason, Some(FailReason::Oom));
        assert_eq!(job.exit_code, Some(137));
        assert_eq!(job.finished_at, Some(fin.finished_at));
        assert_eq!(job.peak_mem_mb, Some(2048));
        assert!(!finalize_job(&pool, &id, &fin).await.unwrap());
    }
}

#[sqlx::test(migrations = false)]
async fn finalize_job_keeps_the_assignment_history(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let id = insert(&pool, new_job("a")).await.id;
    let started = ts("2026-01-01T01:00:00Z");
    let mut tx = pool.begin().await.unwrap();
    mark_running(&mut tx, &id, &[3, 1], &[2, 0], started, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let fin = Finalization {
        status: JobStatus::Done,
        fail_reason: None,
        exit_code: Some(0),
        finished_at: ts("2026-01-01T02:00:00Z"),
        peak_mem_mb: None,
    };
    assert!(finalize_job(&pool, &id, &fin).await.unwrap());
    let job = get_job(&pool, &id).await.unwrap().unwrap();
    assert_eq!(job.assigned_cpus, vec![3, 1]);
    assert_eq!(job.assigned_gpus, vec![2, 0]);
    assert_eq!(job.started_at, Some(started));
    assert_eq!(job.peak_mem_mb, None);
}

#[sqlx::test(migrations = false)]
async fn lock_job_returns_row_or_none(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let id = insert(&pool, new_job("a")).await.id;
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(lock_job(&mut tx, &id).await.unwrap().unwrap().id, id);
    assert!(
        lock_job(&mut tx, &JobId::generate())
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = false)]
async fn queued_jobs_returns_only_queued_oldest_first(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let late = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-02T00:00:00Z",
        None,
        None,
    )
    .await;
    let early = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    for status in [JobStatus::Running, JobStatus::Cancelling, JobStatus::Done] {
        seed(&pool, "a", 50, status, "2026-01-01T12:00:00Z", None, None).await;
    }
    let got: Vec<JobId> = queued_jobs(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(got, vec![early, late]);
}

#[sqlx::test(migrations = false)]
async fn count_jobs_counts_active_and_queued(pool: PgPool) {
    migrate(&pool).await.unwrap();
    assert_eq!(
        count_jobs(&pool).await.unwrap(),
        JobCounts {
            active: 0,
            queued: 0
        }
    );
    let seeded = [
        (JobStatus::Queued, 3),
        (JobStatus::Running, 2),
        (JobStatus::Cancelling, 1),
        (JobStatus::Done, 1),
        (JobStatus::Failed, 1),
        (JobStatus::Cancelled, 1),
    ];
    for (status, n) in seeded {
        for _ in 0..n {
            seed(&pool, "a", 50, status, "2026-01-01T00:00:00Z", None, None).await;
        }
    }

    let counts = count_jobs(&pool).await.unwrap();

    assert_eq!(
        counts,
        JobCounts {
            active: 3,
            queued: 3
        }
    );
}

#[sqlx::test(migrations = false)]
async fn active_jobs_returns_running_and_cancelling_only(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let running = seed(
        &pool,
        "a",
        50,
        JobStatus::Running,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let cancelling = seed(
        &pool,
        "a",
        50,
        JobStatus::Cancelling,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    for status in [
        JobStatus::Queued,
        JobStatus::Done,
        JobStatus::Failed,
        JobStatus::Cancelled,
    ] {
        seed(&pool, "a", 50, status, "2026-01-01T00:00:00Z", None, None).await;
    }
    let mut got: Vec<JobId> = active_jobs(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|j| j.id)
        .collect();
    got.sort();
    let mut want = vec![running, cancelling];
    want.sort();
    assert_eq!(got, want);
}

#[sqlx::test(migrations = false)]
async fn active_jobs_ignores_queued_jobs_added_later(pool: PgPool) {
    migrate(&pool).await.unwrap();
    seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let before = active_jobs(&pool).await.unwrap().len();
    seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-02T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(active_jobs(&pool).await.unwrap().len(), before);
}

#[sqlx::test(migrations = false)]
async fn list_sort_submitted_is_newest_first(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let a = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let b = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-03T00:00:00Z",
        None,
        None,
    )
    .await;
    let c = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-02T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(ids(&pool, &filter(JobSort::Submitted)).await, vec![b, c, a]);
}

#[sqlx::test(migrations = false)]
async fn list_sort_started_is_descending_nulls_last_then_newest_submitted(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let s = "2026-01-05T00:00:00Z";
    let old = seed(
        &pool,
        "a",
        50,
        JobStatus::Running,
        "2026-01-01T00:00:00Z",
        Some("2026-01-02T00:00:00Z"),
        None,
    )
    .await;
    let new = seed(
        &pool,
        "a",
        50,
        JobStatus::Running,
        "2026-01-01T00:00:00Z",
        Some("2026-01-04T00:00:00Z"),
        None,
    )
    .await;
    let tie_early = seed(
        &pool,
        "a",
        50,
        JobStatus::Running,
        "2026-01-02T00:00:00Z",
        Some(s),
        None,
    )
    .await;
    let tie_late = seed(
        &pool,
        "a",
        50,
        JobStatus::Running,
        "2026-01-03T00:00:00Z",
        Some(s),
        None,
    )
    .await;
    let null_early = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-06T00:00:00Z",
        None,
        None,
    )
    .await;
    let null_late = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-07T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(
        ids(&pool, &filter(JobSort::Started)).await,
        vec![tie_late, tie_early, new, old, null_late, null_early]
    );
}

#[sqlx::test(migrations = false)]
async fn list_sort_finished_is_descending_nulls_last_then_newest_submitted(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let f = "2026-02-01T00:00:00Z";
    let old = seed(
        &pool,
        "a",
        50,
        JobStatus::Done,
        "2026-01-01T00:00:00Z",
        None,
        Some("2026-01-10T00:00:00Z"),
    )
    .await;
    let tie_early = seed(
        &pool,
        "a",
        50,
        JobStatus::Done,
        "2026-01-02T00:00:00Z",
        None,
        Some(f),
    )
    .await;
    let tie_late = seed(
        &pool,
        "a",
        50,
        JobStatus::Done,
        "2026-01-03T00:00:00Z",
        None,
        Some(f),
    )
    .await;
    let null_early = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-04T00:00:00Z",
        None,
        None,
    )
    .await;
    let null_late = seed(
        &pool,
        "a",
        50,
        JobStatus::Queued,
        "2026-01-05T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(
        ids(&pool, &filter(JobSort::Finished)).await,
        vec![tie_late, tie_early, old, null_late, null_early]
    );
}

#[sqlx::test(migrations = false)]
async fn list_sort_priority_is_descending_then_newest_submitted(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let low = seed(
        &pool,
        "a",
        10,
        JobStatus::Queued,
        "2026-01-09T00:00:00Z",
        None,
        None,
    )
    .await;
    let high_early = seed(
        &pool,
        "a",
        90,
        JobStatus::Queued,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let high_late = seed(
        &pool,
        "a",
        90,
        JobStatus::Queued,
        "2026-01-02T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(
        ids(&pool, &filter(JobSort::Priority)).await,
        vec![high_late, high_early, low]
    );
}

#[sqlx::test(migrations = false)]
async fn list_sort_user_is_ascending_then_newest_submitted(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let bob = seed(
        &pool,
        "bob",
        50,
        JobStatus::Queued,
        "2026-01-09T00:00:00Z",
        None,
        None,
    )
    .await;
    let alice_early = seed(
        &pool,
        "alice",
        50,
        JobStatus::Queued,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let alice_late = seed(
        &pool,
        "alice",
        50,
        JobStatus::Queued,
        "2026-01-02T00:00:00Z",
        None,
        None,
    )
    .await;
    assert_eq!(
        ids(&pool, &filter(JobSort::User)).await,
        vec![alice_late, alice_early, bob]
    );
}

#[sqlx::test(migrations = false)]
async fn list_jobs_filters_and_total(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let a1 = seed(
        &pool,
        "alice",
        50,
        JobStatus::Queued,
        "2026-01-01T00:00:00Z",
        None,
        None,
    )
    .await;
    let a2 = seed(
        &pool,
        "alice",
        50,
        JobStatus::Done,
        "2026-01-02T00:00:00Z",
        None,
        None,
    )
    .await;
    let a3 = seed(
        &pool,
        "alice",
        50,
        JobStatus::Failed,
        "2026-01-03T00:00:00Z",
        None,
        None,
    )
    .await;
    let b1 = seed(
        &pool,
        "bob",
        50,
        JobStatus::Queued,
        "2026-01-04T00:00:00Z",
        None,
        None,
    )
    .await;

    let all = filter(JobSort::Submitted);
    assert_eq!(list_jobs(&pool, &all).await.unwrap().1, 4);

    let mut f = filter(JobSort::Submitted);
    f.user = Some("alice".to_owned());
    assert_eq!(
        ids(&pool, &f).await,
        vec![a3.clone(), a2.clone(), a1.clone()]
    );

    f.states = Some(vec![JobStatus::Queued, JobStatus::Failed]);
    assert_eq!(ids(&pool, &f).await, vec![a3.clone(), a1]);

    let mut f = filter(JobSort::Submitted);
    f.states = Some(vec![JobStatus::Queued]);
    assert_eq!(ids(&pool, &f).await.len(), 2);

    let mut f = filter(JobSort::Submitted);
    f.since = Some(ts("2026-01-02T00:00:00Z"));
    assert_eq!(ids(&pool, &f).await, vec![b1, a3, a2]);
}

#[sqlx::test(migrations = false)]
async fn list_jobs_pages_but_counts_all_matches(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let mut created = Vec::new();
    for day in 1..=5 {
        let at = format!("2026-01-0{day}T00:00:00Z");
        created.push(seed(&pool, "alice", 50, JobStatus::Queued, &at, None, None).await);
    }
    seed(
        &pool,
        "bob",
        50,
        JobStatus::Queued,
        "2026-01-06T00:00:00Z",
        None,
        None,
    )
    .await;
    let mut f = filter(JobSort::Submitted);
    f.user = Some("alice".to_owned());
    f.limit = 2;
    f.offset = 1;
    let (page, total) = list_jobs(&pool, &f).await.unwrap();
    assert_eq!(total, 5);
    let got: Vec<JobId> = page.into_iter().map(|j| j.id).collect();
    assert_eq!(got, vec![created[3].clone(), created[2].clone()]);
    f.offset = 10;
    let (page, total) = list_jobs(&pool, &f).await.unwrap();
    assert_eq!((page.len(), total), (0, 5));
}

#[sqlx::test(migrations = false)]
async fn unknown_status_in_database_is_an_error(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let id = insert(&pool, new_job("a")).await.id;
    sqlx::query("ALTER TABLE qjob.jobs DROP CONSTRAINT jobs_status_check")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE qjob.jobs SET status = 'weird'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(get_job(&pool, &id).await.is_err());
}

#[sqlx::test(migrations = false)]
async fn out_of_range_integer_in_database_is_an_error(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let id = insert(&pool, new_job("a")).await.id;
    sqlx::query("UPDATE qjob.jobs SET req_cpus = -1")
        .execute(&pool)
        .await
        .unwrap();
    assert!(get_job(&pool, &id).await.is_err());
}

#[sqlx::test(migrations = false)]
async fn insert_token_reports_duplicates(pool: PgPool) {
    migrate(&pool).await.unwrap();
    assert!(insert_token(&pool, "alice", "h1").await.unwrap());
    assert!(!insert_token(&pool, "alice", "h2").await.unwrap());
    assert!(!insert_token(&pool, "bob", "h1").await.unwrap());
    assert!(insert_token(&pool, "bob", "h3").await.unwrap());
}

#[sqlx::test(migrations = false)]
async fn user_for_token_hash_finds_owner(pool: PgPool) {
    migrate(&pool).await.unwrap();
    insert_token(&pool, "alice", "h1").await.unwrap();
    assert_eq!(
        user_for_token_hash(&pool, "h1").await.unwrap().as_deref(),
        Some("alice")
    );
    assert_eq!(user_for_token_hash(&pool, "nope").await.unwrap(), None);
}

#[sqlx::test(migrations = false)]
async fn update_resources_round_trips_and_keeps_gpu_order(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let before = get_resources(&pool).await.unwrap();
    assert_eq!(
        (before.total_cpus, before.total_mem_mb, before.enforce_mem),
        (1, 1024, true)
    );
    assert_eq!(before.gpu_ids, Vec::<u32>::new());
    let row = ResourceRow {
        total_cpus: 16,
        gpu_ids: vec![2, 0, 1],
        total_mem_mb: 65536,
        max_walltime_sec: Some(86400),
        enforce_mem: false,
        reservation_mode: ReservationMode::SelfService,
        reservation_max_gpus: Some(2),
        reservation_max_sec: Some(3600),
        updated_at: before.updated_at,
    };
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(lock_resources(&mut tx).await.unwrap(), before);
    update_resources(&mut tx, &row).await.unwrap();
    tx.commit().await.unwrap();
    let after = get_resources(&pool).await.unwrap();
    assert_eq!(after.total_cpus, 16);
    assert_eq!(after.gpu_ids, vec![2, 0, 1]);
    assert_eq!(after.total_mem_mb, 65536);
    assert_eq!(after.max_walltime_sec, Some(86400));
    assert!(!after.enforce_mem);
    assert_eq!(after.reservation_mode, ReservationMode::SelfService);
    assert_eq!(after.reservation_max_gpus, Some(2));
    assert_eq!(after.reservation_max_sec, Some(3600));
    assert!(after.updated_at > before.updated_at);
}

/// Runs `FOR UPDATE NOWAIT` on another connection and returns the SQLSTATE if it fails.
async fn nowait_error(pool: &PgPool, sql: &'static str, id: Option<&JobId>) -> Option<String> {
    let mut conn = pool.acquire().await.unwrap();
    let mut query = sqlx::query(sql);
    if let Some(id) = id {
        query = query.bind(id.as_str().to_owned());
    }
    match query.fetch_all(&mut *conn).await {
        Ok(_) => None,
        Err(sqlx::Error::Database(e)) => Some(e.code().unwrap().into_owned()),
        Err(e) => panic!("unexpected error: {e}"),
    }
}

const JOB_NOWAIT: &str = "SELECT id FROM qjob.jobs WHERE id = $1 FOR UPDATE NOWAIT";
const RESOURCES_NOWAIT: &str = "SELECT total_cpus FROM qjob.resources FOR UPDATE NOWAIT";
const LOCK_NOT_AVAILABLE: &str = "55P03";

#[sqlx::test(migrations = false)]
async fn lock_job_holds_the_row_lock_until_the_transaction_ends(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let locked = insert(&pool, new_job("a")).await.id;
    let other = insert(&pool, new_job("a")).await.id;
    let mut tx = pool.begin().await.unwrap();
    lock_job(&mut tx, &locked).await.unwrap().unwrap();
    assert_eq!(
        nowait_error(&pool, JOB_NOWAIT, Some(&locked))
            .await
            .as_deref(),
        Some(LOCK_NOT_AVAILABLE)
    );
    assert_eq!(nowait_error(&pool, JOB_NOWAIT, Some(&other)).await, None);
    tx.commit().await.unwrap();
    assert_eq!(nowait_error(&pool, JOB_NOWAIT, Some(&locked)).await, None);
}

#[sqlx::test(migrations = false)]
async fn lock_resources_holds_the_row_lock_until_the_transaction_ends(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    lock_resources(&mut tx).await.unwrap();
    assert_eq!(
        nowait_error(&pool, RESOURCES_NOWAIT, None).await.as_deref(),
        Some(LOCK_NOT_AVAILABLE)
    );
    tx.rollback().await.unwrap();
    assert_eq!(nowait_error(&pool, RESOURCES_NOWAIT, None).await, None);
}

fn new_reservation(name: &str, members: &[&str]) -> NewReservation {
    NewReservation {
        name: name.to_owned(),
        owner: "alice".to_owned(),
        members: members.iter().map(|m| (*m).to_owned()).collect(),
        gpu_ids: vec![0, 1],
        cpu_ids: vec![0, 1, 2, 3],
        mem_mb: 4096,
        active: true,
        duration_sec: None,
        expires_at: None,
    }
}

async fn create(pool: &PgPool, new: &NewReservation, now: Timestamp) -> qjob_db::ReservationRow {
    let mut tx = pool.begin().await.unwrap();
    let row = insert_reservation(&mut tx, new, now).await.unwrap();
    tx.commit().await.unwrap();
    row
}

#[sqlx::test(migrations = false)]
async fn a_reservation_round_trips_with_its_members(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let now = ts("2026-01-02T03:04:05Z");
    let mut new = new_reservation("lab", &["carol", "alice", "bob"]);
    new.gpu_ids = vec![3, 1];
    new.cpu_ids = vec![8, 2, 5];
    new.expires_at = Some(ts("2026-01-02T05:04:05Z"));
    let inserted = create(&pool, &new, now).await;
    let expected = qjob_db::ReservationRow {
        id: inserted.id,
        name: "lab".to_owned(),
        owner: "alice".to_owned(),
        members: vec!["alice".to_owned(), "bob".to_owned(), "carol".to_owned()],
        gpu_ids: vec![1, 3],
        cpu_ids: vec![2, 5, 8],
        mem_mb: 4096,
        active: true,
        duration_sec: None,
        expires_at: Some(ts("2026-01-02T05:04:05Z")),
        created_at: now,
        activated_at: Some(now),
    };
    assert_eq!(inserted, expected);
    assert_eq!(list_reservations(&pool).await.unwrap(), vec![expected]);

    let mut waiting = new_reservation("later", &["dave"]);
    waiting.active = false;
    waiting.duration_sec = Some(600);
    let waiting = create(&pool, &waiting, ts("2026-01-02T03:04:06Z")).await;
    assert!(!waiting.active);
    assert_eq!(waiting.duration_sec, Some(600));
    assert_eq!(waiting.activated_at, None);
    let names: Vec<String> = list_reservations(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, ["lab", "later"]);
}

#[sqlx::test(migrations = false)]
async fn a_user_cannot_be_in_two_reservations(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let now = ts("2026-01-02T03:04:05Z");
    create(&pool, &new_reservation("one", &["alice", "bob"]), now).await;
    let mut tx = pool.begin().await.unwrap();
    let second = insert_reservation(&mut tx, &new_reservation("two", &["bob"]), now).await;
    assert!(second.is_err());
}

#[sqlx::test(migrations = false)]
async fn deleting_a_reservation_frees_its_members_and_jobs(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let now = ts("2026-01-02T03:04:05Z");
    let reservation = create(&pool, &new_reservation("lab", &["alice", "bob"]), now).await;
    let id = insert(&pool, new_job("alice")).await.id;
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &id, &[0], &[1], now, Some(reservation.id))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let job = get_job(&pool, &id).await.unwrap().unwrap();
    assert_eq!(job.reservation_id, Some(reservation.id));

    let mut tx = pool.begin().await.unwrap();
    assert!(delete_reservation(&mut tx, reservation.id).await.unwrap());
    assert!(!delete_reservation(&mut tx, reservation.id).await.unwrap());
    tx.commit().await.unwrap();
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM qjob.reservation_members")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(members, 0);
    assert_eq!(list_reservations(&pool).await.unwrap(), Vec::new());
    let job = get_job(&pool, &id).await.unwrap().unwrap();
    assert_eq!(job.reservation_id, None);
    assert_eq!(job.status, JobStatus::Running);
}

#[sqlx::test(migrations = false)]
async fn update_replaces_members_and_resources(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let now = ts("2026-01-02T03:04:05Z");
    let mut new = new_reservation("lab", &["alice", "bob"]);
    new.active = false;
    new.duration_sec = Some(600);
    let mut row = create(&pool, &new, now).await;
    assert_eq!(row.activated_at, None);

    let later = ts("2026-01-02T04:00:00Z");
    row.members = vec!["bob".to_owned(), "erin".to_owned()];
    row.gpu_ids = vec![2];
    row.cpu_ids = vec![6, 7];
    row.mem_mb = 1024;
    row.active = true;
    row.duration_sec = None;
    row.expires_at = Some(ts("2026-01-02T04:10:00Z"));
    row.activated_at = Some(later);
    let mut tx = pool.begin().await.unwrap();
    update_reservation(&mut tx, &row).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(list_reservations(&pool).await.unwrap(), vec![row.clone()]);

    // The name, the owner and the creation time are not written.
    let mut changed = row.clone();
    changed.name = "other".to_owned();
    changed.owner = "mallory".to_owned();
    changed.created_at = ts("2020-01-01T00:00:00Z");
    changed.members = vec!["bob".to_owned()];
    let mut tx = pool.begin().await.unwrap();
    update_reservation(&mut tx, &changed).await.unwrap();
    tx.commit().await.unwrap();
    let stored = list_reservations(&pool).await.unwrap();
    assert_eq!(stored[0].name, "lab");
    assert_eq!(stored[0].owner, "alice");
    assert_eq!(stored[0].created_at, now);
    assert_eq!(stored[0].members, vec!["bob".to_owned()]);
}

#[sqlx::test(migrations = false)]
async fn mark_running_records_the_reservation(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let now = ts("2026-01-02T03:04:05Z");
    let reservation = create(&pool, &new_reservation("lab", &["alice"]), now).await;
    let inside = insert(&pool, new_job("alice")).await.id;
    let shared = insert(&pool, new_job("bob")).await.id;
    let mut tx = pool.begin().await.unwrap();
    mark_running(&mut tx, &inside, &[0], &[0], now, Some(reservation.id))
        .await
        .unwrap();
    mark_running(&mut tx, &shared, &[9], &[], now, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let inside = get_job(&pool, &inside).await.unwrap().unwrap();
    let shared = get_job(&pool, &shared).await.unwrap().unwrap();
    assert_eq!(inside.reservation_id, Some(reservation.id));
    assert_eq!(shared.reservation_id, None);
}

/// A queued job belongs to no reservation yet (design §8).
#[sqlx::test(migrations = false)]
async fn requeue_job_forgets_the_reservation_that_started_it(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let now = ts("2026-01-02T03:04:05Z");
    let reservation = create(&pool, &new_reservation("lab", &["alice"]), now).await;
    let id = insert(&pool, new_job("alice")).await.id;
    let mut tx = pool.begin().await.unwrap();
    assert!(
        mark_running(&mut tx, &id, &[0], &[0], now, Some(reservation.id))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    assert!(requeue_job(&pool, &id, None, None).await.unwrap());
    let job = get_job(&pool, &id).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Queued);
    assert_eq!(job.reservation_id, None);
}

#[sqlx::test(migrations = false)]
async fn resources_default_to_admin_mode_without_limits(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let row = get_resources(&pool).await.unwrap();
    assert_eq!(row.reservation_mode, ReservationMode::Admin);
    assert_eq!(row.reservation_max_gpus, None);
    assert_eq!(row.reservation_max_sec, None);
}

#[sqlx::test(migrations = false)]
async fn a_reservation_needs_a_gpu(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let mut new = new_reservation("lab", &["alice"]);
    new.gpu_ids = vec![];
    let mut tx = pool.begin().await.unwrap();
    let result = insert_reservation(&mut tx, &new, ts("2026-01-02T03:04:05Z")).await;
    assert!(matches!(result, Err(qjob_db::DbError::Sqlx(_))));
}

#[sqlx::test(migrations = false)]
async fn reservation_id_arrays_are_stored_ascending(pool: PgPool) {
    migrate(&pool).await.unwrap();
    let now = ts("2026-01-02T03:04:05Z");
    let mut new = new_reservation("lab", &["alice"]);
    new.gpu_ids = vec![3, 1, 2];
    new.cpu_ids = vec![8, 2, 5];
    let mut row = create(&pool, &new, now).await;
    let stored = |pool: PgPool| async move {
        sqlx::query_as::<_, (Vec<i32>, Vec<i32>)>("SELECT gpu_ids, cpu_ids FROM qjob.reservations")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(stored(pool.clone()).await, (vec![1, 2, 3], vec![2, 5, 8]));

    row.gpu_ids = vec![7, 4];
    row.cpu_ids = vec![9, 6, 0];
    let mut tx = pool.begin().await.unwrap();
    update_reservation(&mut tx, &row).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(stored(pool).await, (vec![4, 7], vec![0, 6, 9]));
}
