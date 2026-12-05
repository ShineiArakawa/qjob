//! The `qjob` binary end to end: a daemon started with `qjob admin daemon` on a test
//! database, driven through the API and the command line. Jobs run as the user running the
//! tests, without a cgroup.

mod common;

use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::process::{Child, Output, Stdio};
use std::time::{Duration, Instant};

use common::daemon::{TestDaemon, WAIT, current_user, daemon_command, free_port, lock_sessions};
use common::fresh_db;
use nix::sys::signal::Signal;
use qjob_api::resource::ResourceUpdateRequest;
use qjob_core::job::{FailReason, JobStatus};
use sqlx::PgPool;

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Asserts that the command exited 0 and returns its stdout.
fn succeeded(output: &Output, what: &str) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{what}: {}{}",
        stdout(output),
        stderr(output)
    );
    stdout(output)
}

/// A `qjob admin daemon` that is not a [`TestDaemon`]; killed and reaped when dropped.
struct Other(Option<Child>);

impl Other {
    /// Starts a daemon on `db_url` with its own port and state directory in `dir`.
    fn start(db_url: &str, dir: &Path) -> Self {
        let child = daemon_command(db_url, dir, free_port(), &dir.join("state"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self(Some(child))
    }

    /// Waits up to `timeout` for the exit; returns the exit code and everything printed.
    ///
    /// On timeout the daemon is killed and the test fails with what it printed.
    async fn finish(mut self, timeout: Duration) -> (Option<i32>, String) {
        let deadline = Instant::now() + timeout;
        let mut child = self.0.take().unwrap();
        let ended = loop {
            if child.try_wait().unwrap().is_some() {
                break true;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                break false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let output = child.wait_with_output().unwrap();
        let printed = format!("{}{}", stdout(&output), stderr(&output));
        assert!(
            ended,
            "the daemon still ran after {timeout:?}; it printed:\n{printed}"
        );
        (output.status.code(), printed)
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[sqlx::test(migrations = false)]
async fn job_runs_to_completion(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let job = daemon.submit("echo hello", &[]).await;
    let done = daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;
    assert_eq!(done.exit_code, Some(0));
    assert_eq!(done.assigned_cpus.len(), 1, "{done:?}");
    assert!(done.started_at.unwrap() <= done.finished_at.unwrap());
    let script = std::fs::canonicalize(daemon.work_dir().join("job-0.sh")).unwrap();
    let log = |stream: &str| format!("{}.{}.{stream}.log", script.display(), job.id);
    assert_eq!(done.log_stdout, Some(log("stdout")));
    assert_eq!(done.log_stderr, Some(log("stderr")));
    let out = succeeded(&daemon.cli(&["log", &job.id]), "qjob log");
    assert!(out.contains("hello"), "{out}");
}

#[sqlx::test(migrations = false)]
async fn env_file_variables_reach_jobs(pool: PgPool) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let env_file = dir.path().join("env");
    let lines = [
        "FROM_FILE=file",
        "IN_BOTH=file",
        "QJOB_FROM_FILE=s3cret",
        "PGPASSWORD=s3cret",
        "DATABASE_URL=postgresql://u:s3cret@h/db",
    ];
    std::fs::write(&env_file, lines.join("\n") + "\n").unwrap();
    // The later --env-file wins over the one the harness gives.
    let args = ["--env-file", env_file.to_str().unwrap()];
    let in_both = [("IN_BOTH", "process".into())];
    let mut daemon = TestDaemon::launch(&pool, &args, None, &in_both).await;
    daemon.wait_healthy().await;
    daemon
        .set_resources(&ResourceUpdateRequest {
            total_cpus: Some(1),
            enforce_mem: Some(false),
            ..ResourceUpdateRequest::default()
        })
        .await;

    let names = [
        "FROM_FILE",
        "IN_BOTH",
        "QJOB_FROM_FILE",
        "PGPASSWORD",
        "DATABASE_URL",
    ];
    let script: Vec<String> = names
        .iter()
        .map(|name| format!("echo \"{name}=${{{name}-unset}}\""))
        .collect();
    let job = daemon.submit(&script.join("\n"), &[]).await;
    daemon.wait_status(&job.id, JobStatus::Done, WAIT).await;

    assert_eq!(
        daemon.log(&job.id).await,
        "FROM_FILE=file\nIN_BOTH=process\nQJOB_FROM_FILE=unset\nPGPASSWORD=unset\n\
         DATABASE_URL=unset\n"
    );
}

#[sqlx::test(migrations = false)]
async fn failing_job(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let job = daemon.submit("exit 7", &[]).await;
    let failed = daemon.wait_status(&job.id, JobStatus::Failed, WAIT).await;
    assert_eq!(failed.exit_code, Some(7));
    assert_eq!(failed.fail_reason, None);
}

#[sqlx::test(migrations = false)]
async fn walltime_exceeded(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let job = daemon.submit("sleep 60", &["--walltime", "00:00:02"]).await;
    let failed = daemon.wait_status(&job.id, JobStatus::Failed, WAIT).await;
    assert_eq!(failed.fail_reason, Some(FailReason::Walltime));
    let ran = failed
        .finished_at
        .unwrap()
        .duration_since(failed.started_at.unwrap());
    assert!(ran.as_secs() < 10, "{ran:?}");
}

#[sqlx::test(migrations = false)]
async fn cancel_running(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let job = daemon.submit("sleep 60", &[]).await;
    daemon.wait_status(&job.id, JobStatus::Running, WAIT).await;
    let record = daemon.supervisor_record(&job.id);
    succeeded(&daemon.cli(&["cancel", &job.id]), "qjob cancel");
    daemon
        .wait_status(&job.id, JobStatus::Cancelled, WAIT)
        .await;
    daemon.wait_job_gone(&record).await;
}

#[sqlx::test(migrations = false)]
async fn cancel_queued(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let blocker = daemon.submit("sleep 60", &["--cpus", "4"]).await;
    daemon
        .wait_status(&blocker.id, JobStatus::Running, WAIT)
        .await;
    let job = daemon.submit("echo never", &[]).await;
    assert_eq!(job.status, JobStatus::Queued);
    let cancelled = daemon.client().cancel(&job.id).await.unwrap().unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert_eq!(cancelled.started_at, None);
    daemon.client().cancel(&blocker.id).await.unwrap();
    daemon
        .wait_status(&blocker.id, JobStatus::Cancelled, WAIT)
        .await;
}

#[sqlx::test(migrations = false)]
async fn queue_drains_in_priority_order(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let blocker = daemon.submit("sleep 2", &["--cpus", "4"]).await;
    daemon
        .wait_status(&blocker.id, JobStatus::Running, WAIT)
        .await;
    // Each needs every CPU, so they run one after the other.
    let low = daemon
        .submit("sleep 1", &["--cpus", "4", "--priority", "low"])
        .await;
    let high = daemon
        .submit("sleep 1", &["--cpus", "4", "--priority", "high"])
        .await;
    let low = daemon.wait_status(&low.id, JobStatus::Done, WAIT).await;
    let high = daemon.wait_status(&high.id, JobStatus::Done, WAIT).await;
    let started = |job: &qjob_api::job::JobResponse| job.started_at.unwrap();
    assert!(started(&high) < started(&low), "{high:?}\n{low:?}");
    assert!(high.finished_at.unwrap() <= started(&low));
}

#[sqlx::test(migrations = false)]
async fn second_daemon_is_refused(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let second = Other::start(&fresh_db(&pool).await, dir.path());
    let (code, output) = second.finish(WAIT).await;
    assert!(!matches!(code, Some(0 | 78) | None), "{code:?}: {output}");
    assert!(output.contains("lock"), "{output}");
    daemon.client().health().await.unwrap();
}

#[tokio::test]
async fn database_unreachable_at_start() {
    let closed = free_port();
    let url = format!("postgresql://qjob:s3cret@127.0.0.1:{closed}/qjob");
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let started = Instant::now();
    let (code, output) = Other::start(&url, dir.path())
        .finish(Duration::from_secs(10))
        .await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!matches!(code, Some(0) | None), "{code:?}: {output}");
    assert!(output.contains(&format!("127.0.0.1:{closed}")), "{output}");
    assert!(!output.contains("s3cret"), "{output}");
}

#[sqlx::test(migrations = false)]
async fn lock_connection_loss_stops_daemon(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    let terminated: Vec<bool> = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE application_name = 'qjob-lock' AND datname = current_database()",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(terminated, [true]);
    let status = daemon.wait_exit(Duration::from_secs(5)).await;
    assert!(!status.success(), "{status}");
    assert_eq!(lock_sessions(&pool).await, 0);
}

#[sqlx::test(migrations = false)]
async fn cli_round_trip(pool: PgPool) {
    let daemon = TestDaemon::start(&pool).await;
    let script = daemon.work_dir().join("cli.sh");
    std::fs::write(&script, "echo from-cli\n").unwrap();
    let out = succeeded(
        &daemon.cli(&["submit", script.to_str().unwrap()]),
        "qjob submit",
    );
    let id = out
        .lines()
        .find_map(|line| line.strip_prefix("Submitted job "))
        .unwrap_or_else(|| panic!("no job ID in {out}"))
        .trim()
        .to_owned();
    let listed = succeeded(&daemon.cli(&["status"]), "qjob status");
    assert!(listed.contains(&id), "{listed}");
    let detail = succeeded(&daemon.cli(&["status", &id]), "qjob status <id>");
    assert!(detail.contains(&id), "{detail}");
    succeeded(&daemon.cli(&["resources"]), "qjob resources");
    succeeded(
        &daemon.cli(&["admin", "set-resources", "--cpus", "8"]),
        "qjob admin set-resources",
    );
    assert_eq!(daemon.client().resources().await.unwrap().total_cpus, 8);
    let all = succeeded(&daemon.cli(&["admin", "list-jobs"]), "qjob admin list-jobs");
    assert!(all.contains(&id), "{all}");
    let done = daemon.wait_status(&id, JobStatus::Done, WAIT).await;
    assert_eq!(done.user, current_user());
}

#[sqlx::test(migrations = false)]
async fn sigterm_stops_the_daemon_cleanly(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    daemon.signal(Signal::SIGTERM);
    let status = daemon.wait_exit(WAIT).await;
    assert_eq!(status.code(), Some(0), "{}", daemon.log_tail());
    assert_eq!(lock_sessions(&pool).await, 0);
}

/// Receives the next message on `socket`, or `None` at `deadline`.
fn next_message(socket: &UnixDatagram, deadline: Instant) -> Option<String> {
    let left = deadline.saturating_duration_since(Instant::now());
    socket
        .set_read_timeout(Some(left.max(Duration::from_millis(1))))
        .unwrap();
    let mut buffer = [0_u8; 4096];
    let length = socket.recv(&mut buffer).ok()?;
    Some(String::from_utf8_lossy(&buffer[..length]).into_owned())
}

/// Reads messages from `daemon` until one has the line `wanted`, adding them to `seen`.
fn receive_until(daemon: &TestDaemon, socket: &UnixDatagram, wanted: &str, seen: &mut Vec<String>) {
    let deadline = Instant::now() + WAIT;
    while !seen
        .last()
        .is_some_and(|m| m.lines().any(|line| line == wanted))
    {
        match next_message(socket, deadline) {
            Some(message) => seen.push(message),
            None => daemon.fail(&format!("no {wanted} within {WAIT:?}; got {seen:?}")),
        }
    }
}

#[sqlx::test(migrations = false)]
async fn daemon_notifies_systemd(pool: PgPool) {
    let sockets = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = sockets.path().join("notify");
    let socket = UnixDatagram::bind(&path).unwrap();
    let mut daemon = TestDaemon::launch(&pool, &[], None, &[("NOTIFY_SOCKET", path.into())]).await;
    let mut seen = Vec::new();
    receive_until(&daemon, &socket, "READY=1", &mut seen);
    daemon
        .client()
        .health()
        .await
        .unwrap_or_else(|e| panic!("READY=1 came before /health answered: {e}"));
    assert_eq!(seen.len(), 1, "{seen:?}");
    daemon.wait_healthy().await;
    daemon.signal(Signal::SIGTERM);
    receive_until(&daemon, &socket, "STOPPING=1", &mut seen);
    assert_eq!(daemon.wait_exit(WAIT).await.code(), Some(0));
    let ready = seen.iter().filter(|m| m.contains("READY=1")).count();
    assert_eq!(ready, 1, "{seen:?}");
}
