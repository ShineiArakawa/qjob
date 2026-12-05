//! The `qjob` binary end to end: a daemon started with `qjob admin daemon` on a test
//! database, driven through the API and the command line. Jobs run as the user running the
//! tests, without a cgroup.

mod common;

use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::daemon::{TestDaemon, WAIT, current_user, daemon_command, free_port, lock_sessions};
use common::fresh_db;
use jiff::Timestamp;
use nix::sys::signal::Signal;
use qjob_api::reservation::{ReservationCreateRequest, ReservationStatus, WaitReason};
use qjob_api::resource::ResourceUpdateRequest;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_db::{Finalization, NewJob, finalize_job, insert_job, mark_running};
use qjob_supervisor::procfs::{boot_id, process_start_time};
use qjob_supervisor::protocol::{SUPERVISOR_FILE, SupervisorRecord, write_json};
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

/// IDs as the CLI shows them: runs of consecutive IDs as ranges, `0-1,4`, or a dash for none.
fn ranges(ids: &[u32]) -> String {
    if ids.is_empty() {
        return "\u{2014}".to_owned();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    let mut rest = ids.as_slice();
    while let [first, ..] = rest {
        let run = rest
            .iter()
            .zip(*first..)
            .take_while(|(id, expected)| **id == *expected)
            .count();
        let last = rest[run - 1];
        parts.push(if run == 1 {
            first.to_string()
        } else {
            format!("{first}-{last}")
        });
        rest = &rest[run..];
    }
    parts.join(",")
}

/// The job ID on the `Submitted job <id>` line of `qjob submit`.
fn submitted_id(out: &str) -> String {
    out.lines()
        .find_map(|line| line.strip_prefix("Submitted job "))
        .unwrap_or_else(|| panic!("no job ID in {out}"))
        .trim()
        .to_owned()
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
    let id = submitted_id(&out);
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

/// A running job of another user, put in the database by the test, with a `sleep` in a process
/// group of its own standing in for its supervisor; the sleep is killed when dropped.
struct ForeignJob {
    id: JobId,
    supervisor: Child,
}

impl ForeignJob {
    /// Records the job of `user` as running on `cpus` and `gpus` with a walltime of an hour.
    ///
    /// The daemon is stopped meanwhile, so that it never sees the job without its supervisor and
    /// takes it for lost; it is started again before this returns.
    async fn start(
        daemon: &mut TestDaemon,
        pool: &PgPool,
        user: &str,
        cpus: &[u32],
        gpus: &[u32],
    ) -> Self {
        daemon.stop().await;
        let job = NewJob {
            id: JobId::generate(),
            username: user.into(),
            name: Some("foreign".into()),
            script_path: daemon.work_dir().join("foreign.sh").display().to_string(),
            workdir: None,
            req_cpus: u32::try_from(cpus.len()).unwrap(),
            req_gpus: u32::try_from(gpus.len()).unwrap(),
            req_mem_mb: 512,
            walltime_sec: Some(3600),
            priority: 50,
            log_stdout: None,
            log_stderr: None,
        };
        let id = insert_job(pool, &job).await.unwrap().id;
        let mut tx = pool.begin().await.unwrap();
        assert!(
            mark_running(&mut tx, &id, cpus, gpus, Timestamp::now(), None)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        let supervisor = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let record = SupervisorRecord {
            boot_id: boot_id().unwrap(),
            pid: supervisor.id(),
            start_time: process_start_time(supervisor.id()).unwrap().unwrap(),
            job_pid: None,
            job_start_time: None,
        };
        let dir = daemon.job_dir(id.as_str());
        std::fs::create_dir_all(&dir).unwrap();
        write_json(&dir, SUPERVISOR_FILE, &record).unwrap();
        daemon.restart().await;
        Self { id, supervisor }
    }

    /// Records the job as done, then ends its stand-in supervisor.
    async fn finish(mut self, pool: &PgPool) {
        let done = Finalization {
            status: JobStatus::Done,
            fail_reason: None,
            exit_code: Some(0),
            finished_at: Timestamp::now(),
            peak_mem_mb: None,
        };
        assert!(finalize_job(pool, &self.id, &done).await.unwrap());
        self.supervisor.kill().unwrap();
        self.supervisor.wait().unwrap();
    }
}

impl Drop for ForeignJob {
    fn drop(&mut self) {
        let _ = self.supervisor.kill();
        let _ = self.supervisor.wait();
    }
}

#[sqlx::test(migrations = false)]
async fn a_reservation_waits_for_a_foreign_job_then_confines_its_members(pool: PgPool) {
    let mut daemon = TestDaemon::start(&pool).await;
    daemon
        .set_resources(&ResourceUpdateRequest {
            total_mem_mb: Some(4096),
            ..ResourceUpdateRequest::default()
        })
        .await;
    let me = current_user();
    // GPU 1 brings its share of the CPUs, which depends on the host's topology, and half of the
    // memory. A reservation made and released at once tells which CPUs those are; the other
    // user's job then holds them all, and GPU 1.
    let probe = ReservationCreateRequest {
        gpu_ids: Some(vec![1]),
        for_sec: Some(3600),
        ..ReservationCreateRequest::default()
    };
    let cpus = daemon
        .client()
        .create_reservation(&probe)
        .await
        .unwrap()
        .cpu_ids;
    assert!(daemon.client().release_reservation(&me).await.unwrap());
    let other = "qjob-e2e-other";
    let foreign = ForeignJob::start(&mut daemon, &pool, other, &cpus, &[1]).await;
    let held = format!("job {} ({other}): GPU 1, CPU {}", foreign.id, ranges(&cpus));

    let created = succeeded(
        &daemon.cli(&["reservation", "create", "--gpu-ids", "1", "--for", "1h"]),
        "qjob reservation create",
    );
    for wanted in [
        format!("Created reservation {me}"),
        "Status       : pending".into(),
        "GPUs         : 1 (1 in use, free: —)".into(),
        format!("CPUs         : {} ({} in use)", ranges(&cpus), cpus.len()),
        "Memory       : 2048 MB (0 MB in use)".into(),
        "Until        : 1h after ready".into(),
        format!("Waiting for  : {held} (ends by "),
        "Estimate     : ready by ".into(),
    ] {
        assert!(created.contains(&wanted), "no {wanted:?} in\n{created}");
    }
    let listed = succeeded(
        &daemon.cli(&["reservation", "list"]),
        "qjob reservation list",
    );
    for wanted in [format!("waiting for {held}"), "ready by ".into()] {
        assert!(listed.contains(&wanted), "no {wanted:?} in\n{listed}");
    }

    // The member's job waits, though GPU 0 of the shared pool is free.
    let script = daemon.work_dir().join("member.sh");
    std::fs::write(
        &script,
        "echo \"gpus=$CUDA_VISIBLE_DEVICES\"\n\
         grep Cpus_allowed_list /proc/self/status\n\
         while [ ! -e finish ]; do sleep 0.1; done\n",
    )
    .unwrap();
    let out = succeeded(
        &daemon.cli(&["submit", script.to_str().unwrap(), "--gpus", "1"]),
        "qjob submit",
    );
    assert!(
        out.contains(&format!("Reservation: {me} (pending, ready by ")),
        "{out}"
    );
    let id = submitted_id(&out);
    let detail = succeeded(&daemon.cli(&["status", &id]), "qjob status <id>");
    for wanted in [
        format!("Reservation  : {me}"),
        "Waiting      : reservation is pending".into(),
    ] {
        assert!(detail.contains(&wanted), "no {wanted:?} in\n{detail}");
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let waiting = daemon.client().job(&id).await.unwrap().unwrap();
    assert_eq!(waiting.status, JobStatus::Queued, "{waiting:#?}");
    assert_eq!(waiting.wait_reason, Some(WaitReason::ReservationPending));

    // Once the other user's job has ended, the reservation activates and the job starts in it.
    foreign.finish(&pool).await;
    let running = daemon.wait_status(&id, JobStatus::Running, WAIT).await;
    assert_eq!(running.assigned_gpus, [1], "{running:#?}");
    assert_eq!(running.assigned_cpus.len(), 1, "{running:#?}");
    assert!(
        running.assigned_cpus.iter().all(|cpu| cpus.contains(cpu)),
        "{running:#?}"
    );
    assert_eq!(running.reservation.as_deref(), Some(me.as_str()));
    let reservation = daemon.client().reservation(&me).await.unwrap().unwrap();
    assert_eq!(reservation.status, ReservationStatus::Active);
    assert_eq!(reservation.used_gpus, 1);
    let resources = succeeded(&daemon.cli(&["resources"]), "qjob resources");
    let scope = |name: &str| {
        resources
            .lines()
            .find(|line| line.split_whitespace().next() == Some(name))
            .unwrap_or_else(|| panic!("no {name} scope in\n{resources}"))
            .split_whitespace()
            .take(4)
            .collect::<Vec<_>>()
    };
    let shared: Vec<u32> = (0..4).filter(|cpu| !cpus.contains(cpu)).collect();
    assert_eq!(scope("shared"), ["shared", "0", &ranges(&shared), "2G"]);
    assert_eq!(scope(&me), [me.as_str(), "1", &ranges(&cpus), "2G"]);

    // Released, the reservation is gone and its job runs to the end.
    let released = succeeded(
        &daemon.cli(&["reservation", "release", "--yes"]),
        "qjob reservation release",
    );
    assert!(
        released.contains(&format!("Released reservation {me}")),
        "{released}"
    );
    let listed = succeeded(
        &daemon.cli(&["reservation", "list"]),
        "qjob reservation list",
    );
    assert_eq!(
        listed.trim(),
        "No reservations.\n\nMode: admin (only administrators change reservations)"
    );
    let after = daemon.client().job(&id).await.unwrap().unwrap();
    assert_eq!(after.status, JobStatus::Running, "{after:#?}");
    std::fs::write(daemon.work_dir().join("finish"), "").unwrap();
    daemon.wait_status(&id, JobStatus::Done, WAIT).await;
    let cpu = running.assigned_cpus[0];
    assert_eq!(
        daemon.log(&id).await,
        format!("gpus=1\nCpus_allowed_list:\t{cpu}\n")
    );
}
