//! Reconciliation matches the database's active jobs with their supervisors (design §7.6).
//!
//! A live supervisor is played by a `sleep` this test starts; its PID, start time and the
//! current boot ID go into `supervisor.json`. A temporary directory stands in for the job
//! cgroup, with `cgroup.events` written by the test.

mod common;

use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::slice;
use std::time::{Duration, Instant};

use common::engine_setup::{
    LIMIT, cancelling_job, deps, engine_with, fake_dir, running_job, stop, wait_finished,
};
use common::fake_supervisor::{Behavior, Live};
use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_daemon::engine::{CgroupRoot, Engine, EngineHandle, Event};
use qjob_db::{Finalization, JobRow, active_jobs, finalize_job, get_job};
use qjob_supervisor::cgroup::Controllers;
use qjob_supervisor::procfs::{boot_id, process_start_time};
use qjob_supervisor::protocol::{
    JobResult, RESULT_FILE, SUPERVISOR_FILE, SupervisorRecord, write_json,
};
use sqlx::PgPool;
use tempfile::TempDir;

const FINISHED_AT: &str = "2026-03-04T05:06:07Z";
const OTHER_BOOT: &str = "00000000-0000-0000-0000-000000000000";

/// A `sleep 300` in a process group of its own; killed and reaped when dropped.
struct Sleeper(Child);

impl Sleeper {
    fn start() -> Self {
        let child = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn start_time(&self) -> u64 {
        process_start_time(self.pid()).unwrap().unwrap()
    }

    /// A record naming this process as the supervisor, in this boot.
    fn as_supervisor(&self) -> SupervisorRecord {
        record(self.pid(), self.start_time(), &boot_id().unwrap())
    }

    fn is_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    /// Waits for the process to end and returns the signal that ended it.
    async fn ended_by(&mut self) -> Option<i32> {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status.signal();
            }
            assert!(
                Instant::now() < deadline,
                "process {} is still running",
                self.pid()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn kill(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn record(pid: u32, start_time: u64, boot: &str) -> SupervisorRecord {
    SupervisorRecord {
        boot_id: boot.into(),
        pid,
        start_time,
        job_pid: None,
        job_start_time: None,
    }
}

/// The record of a supervisor that has exited and been reaped.
fn dead_supervisor() -> SupervisorRecord {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    record(pid, 1, &boot_id().unwrap())
}

/// Migrates the database and builds an engine whose files live in a new temporary directory.
async fn setup(pool: &PgPool) -> (TempDir, Engine, EngineHandle) {
    setup_with(pool, Behavior::Vanish, false).await
}

/// [`setup`] with a fake supervisor behaving as `behavior`; with `cgroup`, [`cgroup_root`]
/// stands in for the job cgroup.
async fn setup_with(
    pool: &PgPool,
    behavior: Behavior,
    cgroup: bool,
) -> (TempDir, Engine, EngineHandle) {
    qjob_db::migrate(pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut deps = deps(pool, tmp.path(), behavior);
    if cgroup {
        let root = cgroup_root(tmp.path());
        fs::create_dir(&root).unwrap();
        deps.cgroup = Some(CgroupRoot {
            path: root,
            controllers: Controllers {
                cpuset: false,
                memory: false,
            },
        });
    }
    let (engine, handle) = engine_with(deps);
    (tmp, engine, handle)
}

fn cgroup_root(tmp: &Path) -> PathBuf {
    tmp.join("cgroup")
}

/// Creates `job-<id>` under the stand-in cgroup root with the given `cgroup.events` and with
/// the `cgroup.kill` of Linux 5.14 and later.
fn job_group(tmp: &Path, id: &JobId, events: &str) -> PathBuf {
    let group = cgroup_root(tmp).join(format!("job-{id}"));
    fs::create_dir(&group).unwrap();
    fs::write(group.join("cgroup.events"), events).unwrap();
    fs::write(group.join("cgroup.kill"), "").unwrap();
    group
}

/// Whether `cgroup.kill` of `group` was written.
fn killed(group: &Path) -> bool {
    match fs::read_to_string(group.join("cgroup.kill")).as_deref() {
        Ok("") | Err(_) => false,
        Ok(text) => {
            assert_eq!(text, "1");
            true
        }
    }
}

/// Creates the job directory with `supervisor.json`.
fn job_dir_with(engine: &Engine, id: &JobId, record: &SupervisorRecord) -> PathBuf {
    let dir = engine.job_dir(id);
    fs::create_dir_all(&dir).unwrap();
    write_json(&dir, SUPERVISOR_FILE, record).unwrap();
    dir
}

fn finished_at() -> Timestamp {
    FINISHED_AT.parse().unwrap()
}

fn write_result(dir: &Path, exit_code: i32) {
    let result = JobResult {
        exit_code: Some(exit_code),
        started_at: None,
        finished_at: finished_at(),
        reason: None,
        oom_kills: 0,
        peak_mem_mb: Some(7),
        message: None,
    };
    write_json(dir, RESULT_FILE, &result).unwrap();
}

async fn row(pool: &PgPool, id: &JobId) -> JobRow {
    get_job(pool, id).await.unwrap().unwrap()
}

fn assert_lost(row: &JobRow) {
    assert_eq!(row.status, JobStatus::Failed);
    assert_eq!(row.fail_reason, Some(FailReason::Lost));
    assert_eq!(row.exit_code, None);
}

async fn finish_as_done(pool: &PgPool, id: &JobId) {
    let done = Finalization {
        status: JobStatus::Done,
        fail_reason: None,
        exit_code: Some(0),
        finished_at: finished_at(),
        peak_mem_mb: None,
    };
    assert!(finalize_job(pool, id, &done).await.unwrap());
}

/// Gives a signal that should not have been sent time to take effect.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

// The table of the brief

#[sqlx::test(migrations = false)]
async fn finished_while_down(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = job_dir_with(&engine, &job.id, &dead_supervisor());
    write_result(&dir, 0);

    engine.reconcile().await.unwrap();

    let row = row(&pool, &job.id).await;
    assert_eq!(row.status, JobStatus::Done);
    assert_eq!(row.fail_reason, None);
    assert_eq!(row.exit_code, Some(0));
    assert_eq!(row.finished_at, Some(finished_at()));
    assert_eq!(row.peak_mem_mb, Some(7));
    assert!(!dir.exists());
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert!(active_jobs(&pool).await.unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
async fn still_running_is_reattached(pool: PgPool) {
    let (tmp, mut engine, handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let mut supervisor = Sleeper::start();
    let dir = job_dir_with(&engine, &job.id, &supervisor.as_supervisor());

    engine.reconcile().await.unwrap();
    assert_eq!(row(&pool, &job.id).await.status, JobStatus::Running);
    assert_eq!(engine.watched(), slice::from_ref(&job.id));
    assert!(dir.exists());
    settle().await;
    assert!(supervisor.is_running());

    let run = tokio::spawn(engine.run());
    supervisor.kill();
    let row = wait_finished(&pool, &job.id).await;
    stop(&handle, run).await;
    assert_lost(&row);
    assert!(!dir.exists());
}

#[sqlx::test(migrations = false)]
async fn missing_supervisor_is_lost(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = job_dir_with(&engine, &job.id, &dead_supervisor());
    let before = Timestamp::now();

    engine.reconcile().await.unwrap();

    let row = row(&pool, &job.id).await;
    assert_lost(&row);
    assert!(row.finished_at.unwrap() >= before);
    assert!(!dir.exists());
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    assert!(active_jobs(&pool).await.unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
async fn no_job_dir_is_lost(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;

    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    assert_eq!(engine.watched(), Vec::<JobId>::new());
}

#[sqlx::test(migrations = false)]
async fn cancelling_and_missing_is_cancelled(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = cancelling_job(&pool, tmp.path()).await;
    let dir = job_dir_with(&engine, &job.id, &dead_supervisor());

    engine.reconcile().await.unwrap();

    let row = row(&pool, &job.id).await;
    assert_eq!(row.status, JobStatus::Cancelled);
    assert_eq!(row.fail_reason, None);
    assert_eq!(row.exit_code, None);
    assert!(!dir.exists());
    assert!(active_jobs(&pool).await.unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
async fn cancelling_and_alive_gets_sigterm(pool: PgPool) {
    let (tmp, mut engine, handle) = setup(&pool).await;
    let job = cancelling_job(&pool, tmp.path()).await;
    let mut supervisor = Sleeper::start();
    job_dir_with(&engine, &job.id, &supervisor.as_supervisor());

    engine.reconcile().await.unwrap();
    assert_eq!(engine.watched(), slice::from_ref(&job.id));
    assert_eq!(supervisor.ended_by().await, Some(15));

    let run = tokio::spawn(engine.run());
    let row = wait_finished(&pool, &job.id).await;
    stop(&handle, run).await;
    assert_eq!(row.status, JobStatus::Cancelled);
    assert_eq!(row.fail_reason, None);
}

#[sqlx::test(migrations = false)]
async fn other_boot_is_dead(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let mut process = Sleeper::start();
    let mut record = record(process.pid(), process.start_time(), OTHER_BOOT);
    record.job_pid = Some(process.pid());
    record.job_start_time = Some(process.start_time());
    job_dir_with(&engine, &job.id, &record);

    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    assert_eq!(engine.watched(), Vec::<JobId>::new());
    settle().await;
    assert!(process.is_running());
}

#[sqlx::test(migrations = false)]
async fn reused_pid_is_dead(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let mut process = Sleeper::start();
    let mut record = process.as_supervisor();
    record.start_time += 1;
    record.job_pid = Some(process.pid());
    record.job_start_time = Some(process.start_time() + 1);
    job_dir_with(&engine, &job.id, &record);

    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    settle().await;
    assert!(process.is_running());
}

#[sqlx::test(migrations = false)]
async fn result_wins_over_dead_supervisor_race(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let mut process = Sleeper::start();
    let mut record = process.as_supervisor();
    record.start_time += 1;
    // The job process is live and identifiable: only the result keeps it from being stopped.
    record.job_pid = Some(process.pid());
    record.job_start_time = Some(process.start_time());
    let dir = job_dir_with(&engine, &job.id, &record);
    write_result(&dir, 0);

    engine.reconcile().await.unwrap();

    let row = row(&pool, &job.id).await;
    assert_eq!(row.status, JobStatus::Done);
    assert_eq!(row.finished_at, Some(finished_at()));
    assert!(!dir.exists());
    settle().await;
    assert!(process.is_running());
}

#[sqlx::test(migrations = false)]
async fn unreadable_supervisor_record_keeps_the_job(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = engine.job_dir(&job.id);
    // A directory in its place makes the read fail (EISDIR), as a passing I/O error would.
    fs::create_dir_all(dir.join(SUPERVISOR_FILE)).unwrap();

    // After an exit event: without the record, the job's processes cannot be found.
    engine.collect(&job.id).await.unwrap();
    assert_eq!(row(&pool, &job.id).await.status, JobStatus::Running);
    assert!(dir.join(SUPERVISOR_FILE).is_dir());
    assert_eq!(engine.watched(), Vec::<JobId>::new());

    // Reconciliation cannot tell whether the supervisor runs and leaves the job alone.
    engine.reconcile().await.unwrap();
    assert_eq!(row(&pool, &job.id).await.status, JobStatus::Running);
    assert!(dir.join(SUPERVISOR_FILE).is_dir());

    let mut process = Sleeper::start();
    let mut record = dead_supervisor();
    record.job_pid = Some(process.pid());
    record.job_start_time = Some(process.start_time());
    fs::remove_dir(dir.join(SUPERVISOR_FILE)).unwrap();
    write_json(&dir, SUPERVISOR_FILE, &record).unwrap();
    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    assert!(!dir.exists());
    assert_eq!(process.ended_by().await, Some(9));
}

#[sqlx::test(migrations = false)]
async fn leftover_directory_is_removed(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    finish_as_done(&pool, &job.id).await;
    let before = format!("{:?}", row(&pool, &job.id).await);
    let dir = job_dir_with(&engine, &job.id, &dead_supervisor());
    write_result(&dir, 0);

    engine.reconcile().await.unwrap();

    assert!(!dir.exists());
    assert_eq!(format!("{:?}", row(&pool, &job.id).await), before);
}

#[sqlx::test(migrations = false)]
async fn lost_job_processes_are_stopped(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let mut process = Sleeper::start();
    let mut record = dead_supervisor();
    record.job_pid = Some(process.pid());
    record.job_start_time = Some(process.start_time());
    job_dir_with(&engine, &job.id, &record);

    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    assert_eq!(process.ended_by().await, Some(9));
}

#[sqlx::test(migrations = false)]
async fn corrupt_result_is_lost(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = job_dir_with(&engine, &job.id, &dead_supervisor());
    fs::write(dir.join(RESULT_FILE), r#"{"exit_code":0,"fin"#).unwrap();

    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    assert!(!dir.exists());
}

// Repetition and the event loop

#[sqlx::test(migrations = false)]
async fn reconcile_leaves_watched_jobs_alone(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup_with(&pool, Behavior::UntilTerm, false).await;
    let launched = running_job(&pool, tmp.path(), |_| {}).await;
    engine.launch(&launched).await.unwrap();
    // The fake records boot "fake": judged afresh, this job would be lost.
    let live = Live::wait(&fake_dir(tmp.path()), launched.id.as_str()).await;
    let reattached = running_job(&pool, tmp.path(), |_| {}).await;
    let mut supervisor = Sleeper::start();
    job_dir_with(&engine, &reattached.id, &supervisor.as_supervisor());
    let mut both = vec![launched.id.clone(), reattached.id.clone()];
    both.sort_unstable();

    engine.reconcile().await.unwrap();
    engine.reconcile().await.unwrap();

    assert_eq!(engine.watched(), both);
    assert_eq!(active_jobs(&pool).await.unwrap().len(), 2);
    assert!(engine.job_dir(&launched.id).exists());
    assert!(engine.job_dir(&reattached.id).exists());
    settle().await;
    assert!(live.is_alive());
    assert!(supervisor.is_running());
    live.terminate();
    live.exited().await;
}

#[sqlx::test(migrations = false)]
async fn tick_runs_reconcile(pool: PgPool) {
    let (tmp, engine, handle) = setup(&pool).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;

    let run = tokio::spawn(engine.run());
    handle.send(Event::Tick);
    let row = wait_finished(&pool, &job.id).await;
    stop(&handle, run).await;
    assert_lost(&row);
}

#[sqlx::test(migrations = false)]
async fn leftover_cleanup_spares_other_entries(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup(&pool).await;
    let jobs = tmp.path().join("state/jobs");
    let unknown = jobs.join(JobId::generate().as_str());
    fs::create_dir_all(&unknown).unwrap();
    let others = ["notes", "ABCDEF012345", "0123456789abc"].map(|name| jobs.join(name));
    for other in &others {
        fs::create_dir(other).unwrap();
    }
    let file = jobs.join(JobId::generate().as_str());
    fs::write(&file, "").unwrap();
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let supervisor = Sleeper::start();
    let active = job_dir_with(&engine, &job.id, &supervisor.as_supervisor());

    engine.reconcile().await.unwrap();

    assert!(!unknown.exists());
    for other in &others {
        assert!(other.exists(), "{}", other.display());
    }
    assert!(file.exists());
    assert!(active.exists());
}

// Cgroups, with a directory standing in for the job cgroup

#[sqlx::test(migrations = false)]
async fn lost_job_cgroup_is_killed(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup_with(&pool, Behavior::Vanish, true).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = job_dir_with(&engine, &job.id, &dead_supervisor());
    let group = job_group(tmp.path(), &job.id, "populated 0\n");

    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    assert!(killed(&group));
    assert!(!dir.exists());
}

#[sqlx::test(migrations = false)]
async fn populated_cgroup_keeps_the_job_active(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup_with(&pool, Behavior::Vanish, true).await;
    let job = running_job(&pool, tmp.path(), |_| {}).await;
    let dir = job_dir_with(&engine, &job.id, &dead_supervisor());
    let group = job_group(tmp.path(), &job.id, "populated 1\n");

    engine.reconcile().await.unwrap();

    assert_eq!(row(&pool, &job.id).await.status, JobStatus::Running);
    assert_eq!(active_jobs(&pool).await.unwrap().len(), 1);
    assert!(killed(&group));
    assert!(dir.exists());
    assert_eq!(engine.watched(), Vec::<JobId>::new());

    fs::write(group.join("cgroup.events"), "populated 0\n").unwrap();
    engine.reconcile().await.unwrap();

    assert_lost(&row(&pool, &job.id).await);
    assert!(!dir.exists());
}

#[sqlx::test(migrations = false)]
async fn leftover_cgroups_are_killed(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup_with(&pool, Behavior::Vanish, true).await;
    let root = cgroup_root(tmp.path());
    let others =
        ["holder", "supervisor", "job-notanid", "job-ABCDEF012345"].map(|name| root.join(name));
    for other in &others {
        fs::create_dir(other).unwrap();
    }
    let finished = running_job(&pool, tmp.path(), |_| {}).await;
    finish_as_done(&pool, &finished.id).await;
    let finished_group = job_group(tmp.path(), &finished.id, "populated 0\n");
    let unknown_group = job_group(tmp.path(), &JobId::generate(), "populated 0\n");
    let active = running_job(&pool, tmp.path(), |_| {}).await;
    let supervisor = Sleeper::start();
    job_dir_with(&engine, &active.id, &supervisor.as_supervisor());
    let active_group = job_group(tmp.path(), &active.id, "populated 1\n");

    engine.reconcile().await.unwrap();

    assert!(killed(&finished_group));
    assert!(killed(&unknown_group));
    assert!(!killed(&active_group));
    for other in &others {
        assert!(!killed(other), "{}", other.display());
    }
    assert_eq!(engine.watched(), slice::from_ref(&active.id));
}

#[sqlx::test(migrations = false)]
async fn stubborn_cgroups_share_one_wait(pool: PgPool) {
    let (tmp, mut engine, _handle) = setup_with(&pool, Behavior::Vanish, true).await;
    let mut groups = Vec::new();
    for _ in 0..2 {
        let job = running_job(&pool, tmp.path(), |_| {}).await;
        job_dir_with(&engine, &job.id, &dead_supervisor());
        groups.push(job_group(tmp.path(), &job.id, "populated 1\n"));
    }
    groups.push(job_group(tmp.path(), &JobId::generate(), "populated 1\n"));

    let started = Instant::now();
    engine.reconcile().await.unwrap();
    let elapsed = started.elapsed();

    for group in &groups {
        assert!(killed(group), "{}", group.display());
    }
    assert_eq!(active_jobs(&pool).await.unwrap().len(), 2);
    // One pass waits about two seconds in all; a wait per group would take about six.
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}
