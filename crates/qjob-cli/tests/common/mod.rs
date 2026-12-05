//! Helpers for tests that run the `qjob` binary.
#![allow(dead_code)]

pub mod daemon;

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use nix::sched::{CpuSet, sched_getaffinity};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use qjob_supervisor::procfs;
use qjob_supervisor::protocol::{
    JobResult, JobSpec, RESULT_FILE, SPEC_FILE, SUPERVISOR_FILE, SupervisorRecord, read_json,
    write_json,
};
use sqlx::{ConnectOptions, PgPool};

/// Job ID used by every test job.
pub const JOB_ID: &str = "a1b2c3d4e5f6";

/// How long a test waits for anything before it fails and kills the supervisor.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The `qjob` binary with every `QJOB_` variable removed from its environment.
pub fn qjob() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qjob"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("QJOB_") {
            command.env_remove(name);
        }
    }
    command
}

/// A job directory whose script, logs and state files share one temporary directory.
pub struct JobDir {
    /// The directory; also the job's working directory.
    pub dir: tempfile::TempDir,
    /// The spec; call [`JobDir::write_spec`] after changing it.
    pub spec: JobSpec,
}

/// How a supervisor run ended.
pub struct Finished {
    /// The supervisor's exit status.
    pub status: ExitStatus,
    /// Everything it wrote to stderr.
    pub stderr: String,
    /// Time from start to exit.
    pub elapsed: Duration,
}

impl JobDir {
    /// Creates `script.sh` with `script_body` and a matching `spec.json`.
    pub fn new(script_body: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("script.sh");
        fs::write(&script, format!("{script_body}\n")).unwrap();
        let log = |stream: &str| dir.path().join(format!("script.sh.{JOB_ID}.{stream}.log"));
        let spec = JobSpec {
            job_id: JOB_ID.into(),
            credentials: None,
            script_path: script.clone(),
            workdir: dir.path().to_path_buf(),
            env: BTreeMap::from([
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("QJOB_JOB_ID".into(), JOB_ID.into()),
                ("CUDA_VISIBLE_DEVICES".into(), "1,3".into()),
            ]),
            cpus: vec![first_allowed_cpu()],
            mem_limit_mb: None,
            walltime_sec: None,
            log_stdout: log("stdout"),
            log_stderr: log("stderr"),
            cgroup: None,
            term_grace_sec: 10,
        };
        let job = Self { dir, spec };
        job.write_spec();
        job
    }

    /// Writes `self.spec` to `spec.json`.
    pub fn write_spec(&self) {
        write_json(self.dir.path(), SPEC_FILE, &self.spec).unwrap();
    }

    /// Starts `qjob internal supervise` on this directory with stderr piped.
    pub fn supervise(&self) -> Child {
        qjob()
            .args(["internal", "supervise"])
            .arg(self.dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Starts the supervisor under a guard that kills it and its job if the test fails.
    pub fn start(&self) -> Running<'_> {
        Running {
            job: self,
            started: Instant::now(),
            child: self.supervise(),
        }
    }

    /// Runs the supervisor to completion.
    pub fn run(&self) -> Finished {
        self.start().wait()
    }

    /// Kills the job's process group, if `supervisor.json` still identifies a live leader.
    fn kill_job(&self) {
        let Some(SupervisorRecord {
            job_pid: Some(pid),
            job_start_time: Some(start_time),
            ..
        }) = self.record()
        else {
            return;
        };
        if pid > 1 && procfs::process_start_time(pid).ok().flatten() == Some(start_time) {
            let _ = killpg(Pid::from_raw(pid.try_into().unwrap()), Signal::SIGKILL);
        }
    }

    /// The parsed `result.json`, if present.
    pub fn result(&self) -> Option<JobResult> {
        read_json(self.dir.path(), RESULT_FILE).unwrap()
    }

    /// The parsed `supervisor.json`, if present.
    pub fn record(&self) -> Option<SupervisorRecord> {
        read_json(self.dir.path(), SUPERVISOR_FILE).ok().flatten()
    }

    /// The job's stdout log; empty if it does not exist.
    pub fn stdout(&self) -> String {
        fs::read_to_string(&self.spec.log_stdout).unwrap_or_default()
    }
}

/// A running supervisor; dropping it kills the supervisor by PID, then the job it started.
pub struct Running<'a> {
    job: &'a JobDir,
    started: Instant,
    child: Child,
}

impl Running<'_> {
    /// The supervisor's PID.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Sends `signal` to the supervisor.
    pub fn signal(&self, signal: Signal) {
        kill(Pid::from_raw(self.pid().try_into().unwrap()), signal).unwrap();
    }

    /// Whether the supervisor has not exited yet.
    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Polls `supervisor.json` until it names the job's process.
    pub fn wait_for_job(&self) -> SupervisorRecord {
        poll_until("the job to start", || {
            self.job.record().filter(|r| r.job_pid.is_some())
        })
    }

    /// Polls until the job creates `name` in the job directory.
    pub fn wait_for_file(&self, name: &str) {
        let path = self.job.dir.path().join(name);
        poll_until(name, || path.exists().then_some(()));
    }

    /// Waits for the supervisor to exit; panics on timeout, leaving the kill to `Drop`.
    pub fn wait(mut self) -> Finished {
        let status = poll_until("the supervisor to exit", || self.child.try_wait().unwrap());
        let elapsed = self.started.elapsed();
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        Finished {
            status,
            stderr,
            elapsed,
        }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.job.kill_job();
    }
}

/// Calls `check` every 10 ms until it returns a value; panics after [`TIMEOUT`].
fn poll_until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(10));
    }
}

fn first_allowed_cpu() -> u32 {
    let allowed = sched_getaffinity(Pid::from_raw(0)).unwrap();
    (0..CpuSet::count())
        .find(|&cpu| allowed.is_set(cpu).unwrap())
        .unwrap()
        .try_into()
        .unwrap()
}

/// The password in [`fresh_db`]: the one sqlx connected with (from `DATABASE_URL`,
/// `PGPASSWORD` or `~/.pgpass`), or `s3cret` for a cluster that trusts every connection.
pub fn db_password(pool: &PgPool) -> String {
    let url = pool.connect_options().to_url_lossy();
    url.password().unwrap_or("s3cret").to_owned()
}

/// The URL of the database `#[sqlx::test]` created, with [`db_password`]; tests check that
/// nothing prints it.
#[allow(clippy::unused_async)] // async to match the other database helpers
pub async fn fresh_db(pool: &PgPool) -> String {
    let options = pool.connect_options();
    format!(
        "postgresql+psycopg://{}:{}@{}:{}/{}",
        options.get_username(),
        db_password(pool),
        options.get_host(),
        options.get_port(),
        options.get_database().unwrap_or_default()
    )
}
