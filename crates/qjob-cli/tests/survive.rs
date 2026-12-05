//! Jobs outlive the daemon: they keep running while it is stopped, killed or restarted, and
//! their results are collected afterwards (design §7.1, §7.5, §7.6). No cgroup; jobs run as
//! the user running the tests.

mod common;

use std::fs;

use common::daemon::{TestDaemon, WAIT, is_running, signal_supervisor};
use jiff::Timestamp;
use nix::sys::signal::Signal;
use qjob_api::job::JobResponse;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_supervisor::protocol::{RESULT_FILE, SupervisorRecord};
use sqlx::PgPool;

/// Asserts that the supervisor and the job process of `record` still run.
fn assert_alive(record: &SupervisorRecord) {
    assert!(
        is_running(record.pid, record.start_time),
        "the supervisor {} is gone",
        record.pid
    );
    let job = record.job_pid.unwrap();
    assert!(
        is_running(job, record.job_start_time.unwrap()),
        "the job process {job} is gone"
    );
}

/// The job's status in the database, read while the daemon is down.
async fn stored_status(pool: &PgPool, id: &str) -> JobStatus {
    let id: JobId = id.parse().unwrap();
    qjob_db::get_job(pool, &id).await.unwrap().unwrap().status
}

/// Submits `script` and waits until it runs; returns the running job and its `supervisor.json`.
async fn running(
    daemon: &TestDaemon,
    script: &str,
    overrides: &[&str],
) -> (JobResponse, SupervisorRecord) {
    let job = daemon.submit(script, overrides).await;
    let job = daemon.wait_status(&job.id, JobStatus::Running, WAIT).await;
    let record = daemon.supervisor_record(&job.id);
    (job, record)
}

/// Asserts that, after a restart, the daemon reports `job` as still running since its start
/// and its supervisor and process are the ones recorded before.
async fn assert_reattached(daemon: &TestDaemon, job: &JobResponse, record: &SupervisorRecord) {
    assert_alive(record);
    let now = daemon.client().job(&job.id).await.unwrap().unwrap();
    assert_eq!(
        (now.status, now.started_at),
        (JobStatus::Running, job.started_at)
    );
}

/// Waits until the supervisor of `record` has ended and left its result, with the daemon down.
async fn wait_result_while_down(daemon: &TestDaemon, id: &str, record: &SupervisorRecord) {
    daemon
        .wait_for("the supervisor to end", WAIT, || {
            !is_running(record.pid, record.start_time)
        })
        .await;
    assert!(daemon.job_dir(id).join(RESULT_FILE).is_file());
}

#[sqlx::test(migrations = false)]
async fn job_survives_graceful_restart(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    let (job, record) = running(&daemon, "sleep 4; echo ok", &[]).await;
    daemon.stop().await;
    assert_alive(&record);
    daemon.restart().await;
    assert_reattached(&daemon, &job, &record).await;
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    assert_eq!(done.exit_code, Some(0));
    assert_eq!(daemon.log(&job.id).await, "ok\n");
}

#[sqlx::test(migrations = false)]
async fn job_survives_daemon_crash(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    let (job, record) = running(&daemon, "sleep 4; echo ok", &[]).await;
    daemon.kill().await;
    assert_alive(&record);
    daemon.restart().await;
    assert_reattached(&daemon, &job, &record).await;
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    assert_eq!(done.exit_code, Some(0));
    assert_eq!(daemon.log(&job.id).await, "ok\n");
}

#[sqlx::test(migrations = false)]
async fn job_finished_while_daemon_was_down(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    // The job ends only once the test lets it, after the daemon has stopped.
    let script = "until [ -e finish ]; do sleep 0.05; done";
    let (job, record) = running(&daemon, script, &[]).await;
    daemon.stop().await;
    assert_eq!(stored_status(&pool, &job.id).await, JobStatus::Running);
    fs::write(daemon.work_dir().join("finish"), "").unwrap();
    wait_result_while_down(&daemon, &job.id, &record).await;
    let restarted = Timestamp::now();
    daemon.restart().await;
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    assert!(done.finished_at.unwrap() < restarted, "{done:?}");
}

#[sqlx::test(migrations = false)]
async fn walltime_is_enforced_while_daemon_is_down(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    let (job, record) = running(&daemon, "sleep 60", &["--walltime", "00:00:02"]).await;
    let id = job.id;
    daemon.stop().await;
    assert_eq!(stored_status(&pool, &id).await, JobStatus::Running);
    wait_result_while_down(&daemon, &id, &record).await;
    let restarted = Timestamp::now();
    daemon.restart().await;
    let failed = daemon.wait_status(&id, JobStatus::Failed, WAIT).await;
    assert_eq!(failed.fail_reason, Some(FailReason::Walltime));
    assert!(failed.finished_at.unwrap() < restarted, "{failed:?}");
}

#[sqlx::test(migrations = false)]
async fn cancel_after_restart(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    let (job, record) = running(&daemon, "sleep 60", &[]).await;
    daemon.stop().await;
    daemon.restart().await;
    let cancel = daemon.cli(&["cancel", &job.id]);
    assert!(cancel.status.success(), "{cancel:?}");
    daemon
        .wait_status(&job.id, JobStatus::Cancelled, WAIT)
        .await;
    daemon.wait_job_gone(&record).await;
}

#[sqlx::test(migrations = false)]
async fn killed_supervisor_is_lost(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let (job, record) = running(&daemon, "sleep 60", &[]).await;
    assert_eq!(daemon.supervisor_pid(&job.id), record.pid);
    assert!(signal_supervisor(&record, Signal::SIGKILL));
    let failed = daemon.wait_status(&job.id, JobStatus::Failed, WAIT).await;
    assert_eq!(failed.fail_reason, Some(FailReason::Lost));
    daemon.wait_job_gone(&record).await;
}

#[sqlx::test(migrations = false)]
async fn daemon_stop_does_not_signal_jobs(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    let script = "trap 'echo got-term' TERM; sleep 3; echo end";
    let (job, record) = running(&daemon, script, &[]).await;
    daemon.stop().await;
    assert_alive(&record);
    daemon.restart().await;
    daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    let log = daemon.log(&job.id).await;
    assert!(!log.contains("got-term"), "{log}");
    assert!(log.contains("end"), "{log}");
}
