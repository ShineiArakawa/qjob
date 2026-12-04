//! Helpers for tests that run the `qjob` binary.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use nix::sched::{CpuSet, sched_getaffinity};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use qjob_supervisor::procfs;
use qjob_supervisor::protocol::{
    JobResult, JobSpec, RESULT_FILE, SPEC_FILE, SUPERVISOR_FILE, SupervisorRecord, read_json,
    write_json,
};

/// Job ID used by every test job.
pub const JOB_ID: &str = "a1b2c3d4e5f6";

/// How long a test waits for the supervisor before killing it.
const SUPERVISOR_TIMEOUT: Duration = Duration::from_secs(30);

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

    /// Waits for the supervisor; on timeout kills it and its job, then panics.
    pub fn wait(&self, mut supervisor: Child, started: Instant) -> Finished {
        let status = loop {
            if let Some(status) = supervisor.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > SUPERVISOR_TIMEOUT {
                supervisor.kill().unwrap();
                supervisor.wait().unwrap();
                self.kill_job();
                panic!("the supervisor did not finish within {SUPERVISOR_TIMEOUT:?}");
            }
            sleep(Duration::from_millis(10));
        };
        let elapsed = started.elapsed();
        let mut stderr = String::new();
        supervisor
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

    /// Runs the supervisor to completion.
    pub fn run(&self) -> Finished {
        let started = Instant::now();
        self.wait(self.supervise(), started)
    }

    /// Polls `supervisor.json` until it names the job's process.
    pub fn wait_for_job(&self) -> SupervisorRecord {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(record) = self.record().filter(|r| r.job_pid.is_some()) {
                return record;
            }
            assert!(Instant::now() < deadline, "the job did not start");
            sleep(Duration::from_millis(10));
        }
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

fn first_allowed_cpu() -> u32 {
    let allowed = sched_getaffinity(Pid::from_raw(0)).unwrap();
    (0..CpuSet::count())
        .find(|&cpu| allowed.is_set(cpu).unwrap())
        .unwrap()
        .try_into()
        .unwrap()
}
