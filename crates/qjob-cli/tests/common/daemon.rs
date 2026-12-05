//! A real `qjob admin daemon` on the test's database, and the guard that cleans up after it.
//!
//! The daemon starts from an empty environment: its database is the one `#[sqlx::test]`
//! created, it listens on 127.0.0.1 on a port found free, and its state directory, env file,
//! token and job scripts live in a temporary directory. Its jobs run as the user running the
//! tests, who is also its administrator. Dropping a [`TestDaemon`] kills the daemon and every
//! supervisor and job it started: they are made to outlive the daemon, so nothing else would.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::net::TcpListener;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::{Pid, Uid, User, getpgrp};
use qjob_api::job::{JobResponse, JobSubmitRequest};
use qjob_api::resource::ResourceUpdateRequest;
use qjob_client::{Client, ClientConfig};
use qjob_core::job::JobStatus;
use qjob_daemon::auth::{generate_token, hash_token};
use qjob_spawn::{pidfd_open, pidfd_send_signal};
use qjob_supervisor::procfs::boot_id;
use qjob_supervisor::protocol::{SPEC_FILE, SUPERVISOR_FILE, SupervisorRecord, read_json};
use sqlx::PgPool;
use tempfile::TempDir;

use super::fresh_db;

/// `PATH` of the daemon, its supervisors and its jobs.
pub const PATH: &str = "/usr/local/bin:/usr/bin:/bin";
/// Longest wait for the daemon to answer or stop, or for a job to move on.
pub const WAIT: Duration = Duration::from_secs(30);
/// Pause between two looks at the state of a job.
const POLL: Duration = Duration::from_millis(100);
/// Lines of the daemon's log shown when a wait fails.
const LOG_TAIL: usize = 60;
/// How long the guard lets supervisors stop their jobs before it kills both.
const SUPERVISOR_STOP: Duration = Duration::from_secs(15);
/// How long the guard waits for a killed process to go.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// The user running the tests.
pub fn current_user() -> String {
    User::from_uid(Uid::current()).unwrap().unwrap().name
}

/// A port on 127.0.0.1 that was free a moment ago and that no other test of this process got.
pub fn free_port() -> u16 {
    static GIVEN: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
    loop {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        if port != 8000 && GIVEN.lock().unwrap().insert(port) {
            return port;
        }
    }
}

/// `qjob admin daemon` on `db_url` from an empty environment, with `dir` as its home and
/// working directory and a missing env file in it.
///
/// It listens on 127.0.0.1:`port`, keeps its state in `state_dir`, has the user running the
/// tests as its administrator, checks every second and gives jobs [`PATH`].
pub fn daemon_command(db_url: &str, dir: &Path, port: u16, state_dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qjob"));
    command
        .env_clear()
        .env("HOME", dir)
        .env("PATH", PATH)
        .env("QJOB_DB_URL", db_url)
        .env("QJOB_DB_POOL_SIZE", "3")
        .env("QJOB_ADMIN_USERS", current_user())
        .env("QJOB_JOB_PATH", PATH)
        .current_dir(dir)
        .arg("--env-file")
        .arg(dir.join("no-such-env-file"))
        .args(["admin", "daemon", "--host", "127.0.0.1", "--port"])
        .arg(port.to_string())
        .args(["--poll-interval", "1", "--state-dir"])
        .arg(state_dir)
        .stdin(Stdio::null());
    command
}

/// Sessions on the test's database that hold the connection of the scheduler lock.
pub async fn lock_sessions(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity \
         WHERE application_name = 'qjob-lock' AND datname = current_database()",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A daemon on the test's database; see the [module documentation](self).
pub struct TestDaemon {
    pool: PgPool,
    dir: TempDir,
    state_dir: PathBuf,
    db_url: String,
    port: u16,
    token: String,
    args: Vec<String>,
    env: Vec<(String, OsString)>,
    child: Option<Child>,
    scripts: AtomicU32,
}

impl TestDaemon {
    /// Starts `qjob admin daemon` on the migrated database and waits until `/health` answers.
    ///
    /// The resources are set to 4 CPUs, GPUs [0, 1] and 8192 MB, memory limits off.
    pub async fn start(pool: &PgPool) -> Self {
        Self::start_with(pool, &[], None).await
    }

    /// [`TestDaemon::start`] with more daemon options and, optionally, a given state directory.
    pub async fn start_with(
        pool: &PgPool,
        extra_args: &[&str],
        state_dir: Option<PathBuf>,
    ) -> Self {
        let mut daemon = Self::launch(pool, extra_args, state_dir, &[]).await;
        daemon.wait_healthy().await;
        daemon
            .set_resources(&ResourceUpdateRequest {
                total_cpus: Some(4),
                gpu_ids: Some(vec![0, 1]),
                total_mem_mb: Some(8192),
                enforce_mem: Some(false),
                ..ResourceUpdateRequest::default()
            })
            .await;
        daemon
    }

    /// Migrates the database, gives the user a token and starts the daemon with the variables
    /// `env` added to its environment; does not wait for it.
    pub async fn launch(
        pool: &PgPool,
        extra_args: &[&str],
        state_dir: Option<PathBuf>,
        env: &[(&str, OsString)],
    ) -> Self {
        qjob_db::migrate(pool).await.unwrap();
        let token = generate_token();
        let stored = qjob_db::insert_token(pool, &current_user(), &hash_token(&token))
            .await
            .unwrap();
        assert!(stored, "the user already has a token");
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.path().join("token"))
            .and_then(|mut file| file.write_all(token.as_bytes()))
            .unwrap();
        let state_dir = state_dir.unwrap_or_else(|| dir.path().join("state"));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&state_dir)
            .unwrap();
        let mut daemon = Self {
            pool: pool.clone(),
            db_url: fresh_db(pool).await,
            dir,
            state_dir,
            port: free_port(),
            token,
            args: extra_args.iter().map(|&arg| arg.to_owned()).collect(),
            env: env
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
            child: None,
            scripts: AtomicU32::new(0),
        };
        daemon.spawn();
        daemon
    }

    /// Starts the process; stdout and stderr are appended to `daemon.log` in the state directory.
    fn spawn(&mut self) {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.log_path())
            .unwrap();
        let child = daemon_command(&self.db_url, self.dir.path(), self.port, &self.state_dir)
            .args(&self.args)
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.child = Some(child);
    }

    /// Waits until `/health` answers; fails if the daemon exits first.
    pub async fn wait_healthy(&mut self) {
        let client = self.client();
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.exited() {
                self.fail(&format!(
                    "the daemon ended with {status} before it answered"
                ));
            }
            if client.health().await.is_ok() {
                return;
            }
            if Instant::now() >= deadline {
                self.fail(&format!("the daemon did not answer within {WAIT:?}"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The daemon's base URL.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// A client authenticated as the user running the tests, an administrator.
    pub fn client(&self) -> Client {
        Client::new(ClientConfig {
            api_url: self.url(),
            token: Some(self.token.clone()),
            token_path: None,
            ca_cert: None,
        })
        .unwrap()
    }

    /// A client for `user`, who is given a token now.
    pub async fn client_for(&self, user: &str) -> Client {
        let token = generate_token();
        let stored = qjob_db::insert_token(&self.pool, user, &hash_token(&token))
            .await
            .unwrap();
        assert!(stored, "{user} already has a token");
        Client::new(ClientConfig {
            api_url: self.url(),
            token: Some(token),
            token_path: None,
            ca_cert: None,
        })
        .unwrap()
    }

    /// The daemon's PID; panics when it is not running.
    pub fn pid(&self) -> u32 {
        self.child.as_ref().expect("the daemon is not running").id()
    }

    /// Sends `signal` to the daemon.
    pub fn signal(&self, signal: Signal) {
        kill(Pid::from_raw(self.pid().try_into().unwrap()), signal).unwrap();
    }

    /// How the daemon ended, once it has; reaps it.
    fn exited(&mut self) -> Option<ExitStatus> {
        let status = self.child.as_mut()?.try_wait().unwrap()?;
        self.child = None;
        Some(status)
    }

    /// Waits for the daemon to end, by itself or after a signal, and returns how it ended.
    pub async fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        assert!(self.child.is_some(), "the daemon is not running");
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.exited() {
                return status;
            }
            if Instant::now() >= deadline {
                self.fail(&format!("the daemon did not end within {timeout:?}"));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Sends SIGTERM and waits for a clean exit.
    pub async fn stop(&mut self) {
        self.signal(Signal::SIGTERM);
        let status = self.wait_exit(WAIT).await;
        if !status.success() {
            self.fail(&format!("the daemon stopped with {status}"));
        }
    }

    /// Sends SIGKILL, then waits until the database has dropped the daemon's lock session.
    pub async fn kill(&mut self) {
        let mut child = self.child.take().expect("the daemon is not running");
        child.kill().unwrap();
        child.wait().unwrap();
        let deadline = Instant::now() + WAIT;
        while lock_sessions(&self.pool).await > 0 {
            if Instant::now() >= deadline {
                self.fail("the lock session outlived the killed daemon");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Polls `check` every 20 ms until it holds; fails after `timeout`, naming `what`.
    pub async fn wait_for(&self, what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while !check() {
            if Instant::now() >= deadline {
                self.fail(&format!("timed out after {timeout:?} waiting for {what}"));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the job process `record` names and the rest of its process group are gone.
    pub async fn wait_job_gone(&self, record: &SupervisorRecord) {
        let (pid, start_time) = (record.job_pid.unwrap(), record.job_start_time.unwrap());
        self.wait_for("the job's processes to go", KILL_WAIT, || {
            !is_running(pid, start_time) && group_members(pid).is_empty()
        })
        .await;
    }

    /// Starts the daemon again on the same database, state directory and port, after stopping
    /// it if it runs, and waits until `/health` answers.
    pub async fn restart(&mut self) {
        if self.child.is_some() && self.exited().is_none() {
            self.stop().await;
        }
        self.spawn();
        self.wait_healthy().await;
    }

    /// Updates the resources as the administrator.
    pub async fn set_resources(&self, request: &ResourceUpdateRequest) {
        if let Err(error) = self.client().set_resources(request).await {
            self.fail(&format!("PUT /resources: {error}"));
        }
    }

    /// Writes `script_body` to a new script in the work directory and submits it from there
    /// with `overrides`, directive arguments such as `["--cpus", "2"]`.
    pub async fn submit(&self, script_body: &str, overrides: &[&str]) -> JobResponse {
        let number = self.scripts.fetch_add(1, Ordering::Relaxed);
        let script = self.work_dir().join(format!("job-{number}.sh"));
        fs::write(&script, format!("{script_body}\n")).unwrap();
        let request = JobSubmitRequest {
            script_path: script.to_string_lossy().into_owned(),
            workdir: Some(self.work_dir().to_string_lossy().into_owned()),
            overrides: overrides.iter().map(|&arg| arg.to_owned()).collect(),
        };
        match self.client().submit(&request).await {
            Ok(job) => job,
            Err(error) => self.fail(&format!("POST /jobs: {error}")),
        }
    }

    /// Polls the job until it has `status`; fails at once if it ends with another.
    pub async fn wait_status(&self, id: &str, status: JobStatus, timeout: Duration) -> JobResponse {
        let client = self.client();
        let deadline = Instant::now() + timeout;
        loop {
            let job = match client.job(id).await {
                Ok(Some(job)) => job,
                Ok(None) => self.fail(&format!("job {id} does not exist")),
                Err(error) => self.fail(&format!("GET /jobs/{id}: {error}")),
            };
            if job.status == status {
                return job;
            }
            if job.status.is_terminal() {
                self.fail(&format!(
                    "job {id} ended {:?}, not {status:?}: {job:#?}",
                    job.status
                ));
            }
            if Instant::now() >= deadline {
                self.fail(&format!(
                    "job {id} is still {:?} after {timeout:?}, not {status:?}",
                    job.status
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// The job's stdout log, through the API.
    pub async fn log(&self, id: &str) -> String {
        match self.client().log(id, "stdout").await {
            Ok(log) => log,
            Err(error) => self.fail(&format!("GET /jobs/{id}/log: {error}")),
        }
    }

    /// The job's `supervisor.json` in the state directory, once it names the job's process.
    pub fn supervisor_record(&self, id: &str) -> SupervisorRecord {
        let dir = self.job_dir(id);
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(Some(record)) = read_json::<SupervisorRecord>(&dir, SUPERVISOR_FILE)
                && record.job_pid.is_some()
            {
                return record;
            }
            if Instant::now() >= deadline {
                self.fail(&format!("no job process is recorded in {}", dir.display()));
            }
            sleep(Duration::from_millis(20));
        }
    }

    /// The PID of the job's supervisor, from its `supervisor.json`.
    pub fn supervisor_pid(&self, id: &str) -> u32 {
        self.supervisor_record(id).pid
    }

    /// The state directory.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// The job's directory in the state directory.
    pub fn job_dir(&self, id: &str) -> PathBuf {
        self.state_dir.join("jobs").join(id)
    }

    /// Where [`TestDaemon::submit`] writes the scripts; also their working directory.
    pub fn work_dir(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    /// Runs the `qjob` binary as a user of this daemon, in the work directory, from an empty
    /// environment plus `HOME`, `USER`, the API URL and the token file; kills it after [`WAIT`].
    pub fn cli(&self, args: &[&str]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_qjob"))
            .env_clear()
            .env("HOME", self.dir.path())
            .env("USER", current_user())
            .env("QJOB_API_URL", self.url())
            .env("QJOB_TOKEN_PATH", self.dir.path().join("token"))
            .current_dir(self.work_dir())
            .arg("--env-file")
            .arg(self.dir.path().join("no-such-env-file"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + WAIT;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                self.fail(&format!("qjob {args:?} did not end in time: {output:?}"));
            }
            sleep(Duration::from_millis(10));
        }
        child.wait_with_output().unwrap()
    }

    fn log_path(&self) -> PathBuf {
        self.state_dir.join("daemon.log")
    }

    /// Everything the daemon wrote, across restarts.
    pub fn daemon_log(&self) -> String {
        fs::read_to_string(self.log_path()).unwrap_or_default()
    }

    /// The last lines the daemon wrote.
    pub fn log_tail(&self) -> String {
        let text = self.daemon_log();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(LOG_TAIL)..].join("\n")
    }

    /// Fails the test with `message` and the tail of the daemon's log.
    pub fn fail(&self, message: &str) -> ! {
        panic!(
            "{message}\n--- last lines of {} ---\n{}",
            self.log_path().display(),
            self.log_tail()
        );
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        stop_jobs(&self.state_dir.join("jobs"));
    }
}

/// What the tests read of `/proc/<pid>/stat`.
struct Stat {
    state: char,
    pgrp: i64,
    start_time: u64,
}

fn stat(pid: u32) -> Option<Stat> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = text[text.rfind(')')? + 1..]
        .split_ascii_whitespace()
        .collect();
    Some(Stat {
        state: fields.first()?.chars().next()?,
        pgrp: fields.get(2)?.parse().ok()?,
        start_time: fields.get(19)?.parse().ok()?,
    })
}

/// Whether `pid` is still the process started at `start_time` and has not exited.
pub fn is_running(pid: u32, start_time: u64) -> bool {
    stat(pid).is_some_and(|stat| stat.start_time == start_time && stat.state != 'Z')
}

/// The processes of group `pgid` that have not exited.
pub fn group_members(pgid: u32) -> Vec<u32> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| {
            stat(pid).is_some_and(|stat| stat.pgrp == i64::from(pgid) && stat.state != 'Z')
        })
        .collect()
}

/// A pidfd for `pid` if it is the live process that started at `start_time` in the boot `boot`
/// (as a record names them) and the host is still in that boot.
///
/// The pidfd is opened before the check, so a PID reused in between cannot pass.
fn open_process(pid: u32, start_time: u64, boot: &str) -> Option<OwnedFd> {
    if pid <= 1 {
        return None;
    }
    let pidfd = pidfd_open(pid).ok()?;
    (boot_id().ok()? == boot && is_running(pid, start_time)).then_some(pidfd)
}

/// Sends `signal` to the supervisor of `record` if it still runs; `false` if not.
pub fn signal_supervisor(record: &SupervisorRecord, signal: Signal) -> bool {
    open_process(record.pid, record.start_time, &record.boot_id)
        .is_some_and(|pidfd| pidfd_send_signal(pidfd.as_fd(), signal as i32).is_ok())
}

/// Waits until the process behind `pidfd` exits; `false` if it has not by `deadline`.
fn wait_pidfd(pidfd: &OwnedFd, deadline: Instant) -> bool {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = PollTimeout::try_from(left).unwrap_or(PollTimeout::MAX);
        let mut fds = [PollFd::new(pidfd.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, timeout) {
            Ok(0) if Instant::now() >= deadline => return false,
            Ok(0) | Err(Errno::EINTR) => {}
            Ok(_) => return true,
            Err(_) => return false,
        }
    }
}

/// `supervisor.json` in `dir`, waiting briefly for a supervisor that is still starting.
fn written_record(dir: &Path) -> Option<SupervisorRecord> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match read_json::<SupervisorRecord>(dir, SUPERVISOR_FILE) {
            Ok(Some(record)) => return Some(record),
            Ok(None) if dir.join(SPEC_FILE).exists() && Instant::now() < deadline => {
                sleep(Duration::from_millis(20));
            }
            _ => return None,
        }
    }
}

/// Ends every supervisor and job recorded under `jobs` and waits for them; never panics.
///
/// The supervisors get SIGTERM, on which they stop their jobs; supervisors still there after
/// [`SUPERVISOR_STOP`] get SIGKILL, and so do the process groups of jobs still running.
/// Only processes whose boot ID, PID and start time match their record are signalled.
fn stop_jobs(jobs: &Path) {
    let dirs: Vec<PathBuf> = fs::read_dir(jobs).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        },
    );
    let supervisors: Vec<OwnedFd> = dirs
        .iter()
        .filter_map(|dir| written_record(dir))
        .filter_map(|record| open_process(record.pid, record.start_time, &record.boot_id))
        .collect();
    for pidfd in &supervisors {
        let _ = pidfd_send_signal(pidfd.as_fd(), Signal::SIGTERM as i32);
    }
    let deadline = Instant::now() + SUPERVISOR_STOP;
    for pidfd in &supervisors {
        if !wait_pidfd(pidfd, deadline) {
            let _ = pidfd_send_signal(pidfd.as_fd(), Signal::SIGKILL as i32);
            wait_pidfd(pidfd, Instant::now() + KILL_WAIT);
        }
    }
    for dir in &dirs {
        let Ok(Some(SupervisorRecord {
            boot_id: boot,
            job_pid: Some(pid),
            job_start_time: Some(start_time),
            ..
        })) = read_json::<SupervisorRecord>(dir, SUPERVISOR_FILE)
        else {
            continue;
        };
        if let Some(pidfd) = open_process(pid, start_time, &boot) {
            let group = Pid::from_raw(i32::try_from(pid).unwrap_or(0));
            if group.as_raw() > 1 && group != getpgrp() {
                let _ = killpg(group, Signal::SIGKILL);
            }
            wait_pidfd(&pidfd, Instant::now() + KILL_WAIT);
        }
        let deadline = Instant::now() + KILL_WAIT;
        while !group_members(pid).is_empty() && Instant::now() < deadline {
            sleep(Duration::from_millis(20));
        }
    }
}
