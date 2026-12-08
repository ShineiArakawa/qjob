//! The supervisor's flow: start the job, wait for its end, clean up and record the result.
//!
//! Single-threaded and synchronous: the job's pidfd and a signalfd are polled together, with
//! the walltime, the kill deadline and the memory sampling period as timeouts.

use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, ExitCode, ExitStatus};
use std::thread::sleep;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SigSet, Signal, killpg};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use nix::unistd::{Pid, getpgrp, getpid};
use qjob_spawn::{Output, SpawnSpec, pidfd_open, spawn};

use crate::cgroup::{Controllers, JobCgroup};
use crate::procfs;
use crate::protocol::{
    EndReason, JobResult, JobSpec, RESULT_FILE, SPEC_FILE, SUPERVISOR_FILE, SupervisorRecord,
    read_json, write_json,
};

/// Period of the memory samples.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
/// How long a job killed by a signal waits for the SIGTERM that may have come with it.
const LATE_SIGTERM_WAIT: Duration = Duration::from_millis(200);
/// How long a cgroup gets to empty after each kill.
const CLEANUP_INTERVAL: Duration = Duration::from_secs(10);
/// How long a process group without a cgroup gets to empty after the kill.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum time between two log lines about a cgroup that does not empty.
const STUCK_LOG_PERIOD: Duration = Duration::from_secs(60);

/// Body of `qjob internal supervise <dir>`: 0 once `result.json` is written, 1 otherwise.
pub fn run(job_dir: &Path) -> ExitCode {
    match supervise(job_dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            log(&message);
            ExitCode::FAILURE
        }
    }
}

/// Writes one diagnostic line to stderr, which the daemon connects to `supervisor.log`.
fn log(message: &str) {
    let _ = writeln!(io::stderr(), "qjob supervisor: {message}");
}

fn supervise(dir: &Path) -> Result<(), String> {
    let signals = Signals::block().map_err(|e| format!("cannot set up signal handling: {e}"))?;
    let result_path = dir.join(RESULT_FILE);
    match result_path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => return Err(format!("{}: already exists", result_path.display())),
        Err(e) => return Err(format!("{}: {e}", result_path.display())),
    }
    let spec = match read_json::<JobSpec>(dir, SPEC_FILE) {
        Ok(Some(spec)) => spec,
        Ok(None) => return Err(format!("{}: no such file", dir.join(SPEC_FILE).display())),
        Err(e) => return Err(format!("{}: {e}", dir.join(SPEC_FILE).display())),
    };
    let result = supervise_job(dir, &spec, &signals);
    write_json(dir, RESULT_FILE, &result).map_err(|e| format!("{}: {e}", result_path.display()))
}

/// Runs the job to its end; every failure ends up in the returned result.
fn supervise_job(dir: &Path, spec: &JobSpec, signals: &Signals) -> JobResult {
    let mut record = match own_record() {
        Ok(record) => record,
        Err(e) => return not_started(format!("cannot identify the supervisor: {e}")),
    };
    if let Err(e) = write_json(dir, SUPERVISOR_FILE, &record) {
        return not_started(format!("{}: {e}", dir.join(SUPERVISOR_FILE).display()));
    }
    let mut job = match Job::start(spec) {
        Ok(job) => job,
        Err(message) => return not_started(message),
    };
    let started_at = Timestamp::now();
    let mut ending = Ending::default();
    match job.track(dir, &mut record) {
        Ok(pidfd) => {
            if let Err(message) = job.wait(pidfd.as_fd(), spec, signals, &mut ending.reason) {
                log(&message);
                ending.message = Some(message);
            }
        }
        Err(message) => {
            log(&message);
            ending.reason = Some(EndReason::Spawn);
            ending.message = Some(message);
        }
    }
    job.finish(signals, ending, started_at)
}

fn own_record() -> io::Result<SupervisorRecord> {
    let pid = std::process::id();
    Ok(SupervisorRecord {
        boot_id: procfs::boot_id()?,
        pid,
        start_time: procfs::process_start_time(pid)?
            .ok_or_else(|| io::Error::other("own /proc entry is missing"))?,
        job_pid: None,
        job_start_time: None,
    })
}

/// The result of a job whose script never ran.
fn not_started(message: String) -> JobResult {
    log(&message);
    JobResult {
        exit_code: None,
        started_at: None,
        finished_at: Timestamp::now(),
        reason: Some(EndReason::Spawn),
        oom_kills: 0,
        peak_mem_mb: None,
        message: Some(message),
    }
}

/// The script's exit status, or minus the number of the signal that ended it.
fn exit_code_of(status: ExitStatus) -> Option<i32> {
    status
        .code()
        .or_else(|| status.signal().map(|signal| -signal))
}

/// What the result reports besides the exit status.
#[derive(Default)]
struct Ending {
    reason: Option<EndReason>,
    message: Option<String>,
}

/// Where the job is in being stopped.
#[derive(Clone, Copy)]
enum Phase {
    Running,
    /// SIGTERM was sent; the kill follows at the given instant.
    Stopping(Instant),
    Killed,
}

/// A started job; dropping it without [`Job::finish`] kills it.
struct Job {
    child: Child,
    group: Group,
    cgroup: Option<JobCgroup>,
    started: Instant,
    peak_bytes: Option<u64>,
    reaped: bool,
}

impl Job {
    /// Creates the cgroup and starts `bash <script>`; on failure nothing is left running.
    fn start(spec: &JobSpec) -> Result<Self, String> {
        let cgroup = spec
            .cgroup
            .as_ref()
            .map(|c| {
                let controllers = Controllers {
                    cpuset: c.cpuset,
                    memory: c.memory,
                };
                JobCgroup::create(
                    &c.root,
                    &spec.job_id,
                    &spec.cpus,
                    spec.mem_limit_mb,
                    controllers,
                )
            })
            .transpose()
            .map_err(|e| format!("cannot create the job's cgroup: {e}"))?;
        let command = SpawnSpec {
            program: "bash".into(),
            args: vec![spec.script_path.clone().into_os_string()],
            env: spec.env.iter().map(|(k, v)| (k.into(), v.into())).collect(),
            cwd: Some(spec.workdir.clone()),
            cgroup_procs: cgroup.as_ref().map(JobCgroup::procs_path),
            new_session: true,
            cpu_affinity: (!spec.cpus.is_empty()).then(|| spec.cpus.clone()),
            credentials: spec.credentials.clone(),
            stdout: Output::File(spec.log_stdout.clone()),
            stderr: Output::File(spec.log_stderr.clone()),
        };
        let mut child = match spawn(&command) {
            Ok(child) => child,
            Err(e) => {
                remove_cgroup(cgroup);
                return Err(format!(
                    "cannot start bash {}: {e}",
                    spec.script_path.display()
                ));
            }
        };
        let started = Instant::now();
        let Some(group) = Group::led_by(child.id()) else {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(cgroup) = &cgroup {
                kill_until_empty(cgroup, CLEANUP_INTERVAL);
            }
            remove_cgroup(cgroup);
            return Err(format!("refusing to signal process group {}", child.id()));
        };
        Ok(Self {
            child,
            group,
            cgroup,
            started,
            peak_bytes: None,
            reaped: false,
        })
    }

    /// Opens the job's pidfd and adds the job's identity to `supervisor.json`.
    fn track(&self, dir: &Path, record: &mut SupervisorRecord) -> Result<OwnedFd, String> {
        let pid = self.child.id();
        let pidfd = pidfd_open(pid).map_err(|e| format!("pidfd_open({pid}): {e}"))?;
        let start_time = procfs::process_start_time(pid)
            .and_then(|t| t.ok_or_else(|| io::ErrorKind::NotFound.into()))
            .map_err(|e| format!("/proc/{pid}/stat: {e}"))?;
        record.job_pid = Some(pid);
        record.job_start_time = Some(start_time);
        write_json(dir, SUPERVISOR_FILE, record)
            .map_err(|e| format!("{}: {e}", dir.join(SUPERVISOR_FILE).display()))?;
        Ok(pidfd)
    }

    /// Waits until the job's main process exits, enforcing the walltime and stop requests.
    ///
    /// On error the job may still be running; [`Job::finish`] kills it.
    fn wait(
        &mut self,
        pidfd: BorrowedFd<'_>,
        spec: &JobSpec,
        signals: &Signals,
        reason: &mut Option<EndReason>,
    ) -> Result<(), String> {
        let walltime = spec
            .walltime_sec
            .map(|sec| self.started + Duration::from_secs(sec.into()));
        let grace = Duration::from_secs(spec.term_grace_sec.into());
        let mut phase = Phase::Running;
        let mut next_sample = self.cgroup.is_some().then(Instant::now);
        loop {
            let now = Instant::now();
            if next_sample.is_some_and(|at| now >= at) {
                self.sample_memory();
                next_sample = Some(now + SAMPLE_INTERVAL);
            }
            match phase {
                Phase::Running if walltime.is_some_and(|at| now >= at) => {
                    log(&format!(
                        "job {} exceeded its walltime; sending SIGTERM",
                        spec.job_id
                    ));
                    *reason = Some(EndReason::Walltime);
                    self.group.signal(Signal::SIGTERM);
                    phase = Phase::Stopping(now + grace);
                }
                Phase::Stopping(at) if now >= at => {
                    log(&format!("job {} outlived SIGTERM; killing it", spec.job_id));
                    self.kill_all();
                    phase = Phase::Killed;
                }
                _ => {}
            }
            let deadline = match phase {
                Phase::Running => walltime,
                Phase::Stopping(at) => Some(at),
                Phase::Killed => None,
            };
            let deadline = deadline.into_iter().chain(next_sample).min();
            let mut fds = [
                PollFd::new(pidfd, PollFlags::POLLIN),
                PollFd::new(signals.as_fd(), PollFlags::POLLIN),
            ];
            poll_for(
                &mut fds,
                deadline.map(|at| at.saturating_duration_since(now)),
            )
            .map_err(|e| format!("poll: {e}"))?;
            if is_ready(&fds[0]) {
                return Ok(());
            }
            let stop =
                is_ready(&fds[1]) && signals.take_stop().map_err(|e| format!("signalfd: {e}"))?;
            if !stop {
                continue;
            }
            match phase {
                Phase::Running => {
                    log(&format!(
                        "asked to stop; sending SIGTERM to job {}",
                        spec.job_id
                    ));
                    *reason = Some(EndReason::Terminated);
                    self.group.signal(Signal::SIGTERM);
                    phase = Phase::Stopping(Instant::now() + grace);
                }
                Phase::Stopping(_) => {
                    log(&format!(
                        "asked to stop during the grace period; killing job {}",
                        spec.job_id
                    ));
                    self.kill_all();
                    phase = Phase::Killed;
                }
                Phase::Killed => {}
            }
        }
    }

    /// Kills whatever is left of the job, reaps it, removes its cgroup and builds the result.
    fn finish(mut self, signals: &Signals, mut ending: Ending, started_at: Timestamp) -> JobResult {
        self.sample_memory();
        self.kill_all();
        let status = self.child.wait();
        self.reaped = true;
        let finished_at = Timestamp::now();
        let (exit_code, signalled) = match status {
            Ok(status) => (exit_code_of(status), status.signal().is_some()),
            Err(e) => {
                let message = format!("cannot wait for the job: {e}");
                log(&message);
                ending.message.get_or_insert(message);
                (None, false)
            }
        };
        if ending.reason.is_none() && signalled {
            match signals.stop_within(LATE_SIGTERM_WAIT) {
                Ok(true) => ending.reason = Some(EndReason::Terminated),
                Ok(false) => {}
                Err(e) => log(&format!("signalfd: {e}")),
            }
        }
        let oom_kills = self.clean_up();
        JobResult {
            exit_code,
            started_at: Some(started_at),
            finished_at,
            reason: ending.reason,
            oom_kills,
            peak_mem_mb: self
                .peak_bytes
                .map(|bytes| u32::try_from(bytes.div_ceil(1 << 20)).unwrap_or(u32::MAX)),
            message: ending.message,
        }
    }

    /// Waits for the killed processes to disappear, removes the cgroup and returns its OOM kills.
    ///
    /// A cgroup is killed again until it is empty, however long that takes. A bare process
    /// group gets a bounded wait: its leader is reaped by now, so its ID may be reused and the
    /// group can no longer be signalled safely.
    fn clean_up(&mut self) -> u64 {
        let Some(cgroup) = self.cgroup.take() else {
            if !self.group.wait_empty(CLEANUP_TIMEOUT) {
                log(&format!(
                    "processes of the job remain after {CLEANUP_TIMEOUT:?}"
                ));
            }
            return 0;
        };
        let rounds = kill_until_empty(&cgroup, CLEANUP_INTERVAL);
        if rounds > 1 {
            log(&format!("the job's cgroup is empty after {rounds} kills"));
        }
        let oom_kills = cgroup.oom_kills().unwrap_or_else(|e| {
            log(&format!("memory.events: {e}"));
            0
        });
        remove_cgroup(Some(cgroup));
        oom_kills
    }

    /// Kills every process of the job: its cgroup, or SIGKILL to the process group.
    fn kill_all(&self) {
        if let Some(cgroup) = &self.cgroup {
            match cgroup.kill() {
                Ok(()) => return,
                Err(e) => log(&format!("{e}; signalling the process group instead")),
            }
        }
        // Once the leader is reaped its group ID may be reused, so the group is left alone.
        if !self.reaped {
            self.group.signal(Signal::SIGKILL);
        }
    }

    fn sample_memory(&mut self) {
        let Some(cgroup) = &self.cgroup else { return };
        match cgroup.sample_mem_bytes() {
            Ok(bytes) => self.peak_bytes = self.peak_bytes.max(bytes),
            Err(e) => log(&format!("memory.stat: {e}")),
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.reaped {
            self.kill_all();
            let _ = self.child.wait();
        }
    }
}

/// Kills the group and waits up to `interval` for it to empty, until it does.
///
/// Returns the number of rounds. A vanished group counts as empty. Errors are retried at the
/// same pace; the log gets the first problem and then one line per [`STUCK_LOG_PERIOD`] at most.
fn kill_until_empty(cgroup: &JobCgroup, interval: Duration) -> u32 {
    let mut rounds = 0;
    let mut logged: Option<Instant> = None;
    loop {
        rounds += 1;
        let killed = cgroup.kill();
        let problem = match cgroup.wait_empty(interval) {
            Ok(true) => return rounds,
            Ok(false) => match killed {
                Ok(()) => format!("the job's cgroup is not empty {interval:?} after the kill"),
                Err(e) => e.to_string(),
            },
            Err(e) => {
                sleep(interval);
                e.to_string()
            }
        };
        if logged.is_none_or(|at| at.elapsed() >= STUCK_LOG_PERIOD) {
            log(&format!("{problem}; still waiting"));
            logged = Some(Instant::now());
        }
    }
}

fn remove_cgroup(cgroup: Option<JobCgroup>) {
    if let Some(Err(e)) = cgroup.map(JobCgroup::remove) {
        log(&format!("cannot remove the job's cgroup: {e}"));
    }
}

/// The job's process group; never the supervisor's own group, its PID or init.
#[derive(Clone, Copy)]
struct Group(Pid);

impl Group {
    /// The group led by `pid`, unless signalling it could hit the supervisor or init.
    fn led_by(pid: u32) -> Option<Self> {
        let pid = Pid::from_raw(i32::try_from(pid).ok().filter(|&pid| pid > 1)?);
        (pid != getpid() && pid != getpgrp()).then_some(Self(pid))
    }

    fn signal(self, signal: Signal) {
        match killpg(self.0, signal) {
            Ok(()) | Err(Errno::ESRCH) => {}
            Err(e) => log(&format!(
                "cannot send {signal} to process group {}: {e}",
                self.0
            )),
        }
    }

    /// Waits until the group has no member left, zombies included; `false` on timeout.
    fn wait_empty(self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while killpg(self.0, None) != Err(Errno::ESRCH) {
            if Instant::now() >= deadline {
                return false;
            }
            sleep(Duration::from_millis(10));
        }
        true
    }
}

/// Stop requests (SIGTERM, SIGINT) and ignored signals (SIGHUP, SIGPIPE), blocked and read
/// from a signalfd. The job still starts with an empty signal mask.
struct Signals(SignalFd);

impl Signals {
    fn block() -> nix::Result<Self> {
        let mut mask = SigSet::empty();
        for signal in [
            Signal::SIGTERM,
            Signal::SIGINT,
            Signal::SIGHUP,
            Signal::SIGPIPE,
        ] {
            mask.add(signal);
        }
        mask.thread_block()?;
        SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC).map(Self)
    }

    /// Drains the pending signals; `true` if one of them asks to stop.
    fn take_stop(&self) -> nix::Result<bool> {
        let mut stop = false;
        while let Some(info) = self.0.read_signal()? {
            let signal = i32::try_from(info.ssi_signo).map(Signal::try_from);
            stop |= matches!(signal, Ok(Ok(Signal::SIGTERM | Signal::SIGINT)));
        }
        Ok(stop)
    }

    /// Waits up to `timeout` for a stop request.
    fn stop_within(&self, timeout: Duration) -> nix::Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.take_stop()? {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            let mut fds = [PollFd::new(self.as_fd(), PollFlags::POLLIN)];
            poll_for(&mut fds, Some(deadline - now))?;
        }
    }
}

impl AsFd for Signals {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// Polls for up to `timeout` (`None`: no limit), rounded up to whole milliseconds.
fn poll_for(fds: &mut [PollFd<'_>], timeout: Option<Duration>) -> nix::Result<()> {
    let timeout = timeout.map_or(PollTimeout::NONE, |t| {
        PollTimeout::try_from(t.as_nanos().div_ceil(1_000_000)).unwrap_or(PollTimeout::MAX)
    });
    match poll(fds, timeout) {
        Ok(_) | Err(Errno::EINTR) => Ok(()),
        Err(e) => Err(e),
    }
}

fn is_ready(fd: &PollFd<'_>) -> bool {
    fd.revents().is_some_and(|events| !events.is_empty())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::thread;

    use super::*;

    const INTERVAL: Duration = Duration::from_millis(20);

    /// A group in an ordinary directory, with the `cgroup.kill` of Linux 5.14 and later.
    fn plain_group(root: &Path) -> JobCgroup {
        let none = Controllers {
            cpuset: false,
            memory: false,
        };
        let group = JobCgroup::create(root, "abc", &[0], None, none).unwrap();
        fs::write(root.join("job-abc/cgroup.kill"), "").unwrap();
        group
    }

    /// Replaces `path` with `content` from another thread after `delay`.
    fn later(path: &Path, delay: Duration, content: &'static str) -> thread::JoinHandle<()> {
        let path = path.to_path_buf();
        thread::spawn(move || {
            thread::sleep(delay);
            if path.is_dir() {
                fs::remove_dir(&path).unwrap();
            }
            fs::write(&path, content).unwrap();
        })
    }

    #[test]
    fn kill_until_empty_returns_only_once_the_group_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let group = plain_group(tmp.path());
        let events = tmp.path().join("job-abc/cgroup.events");
        fs::write(&events, "populated 1\n").unwrap();
        let flip = later(&events, Duration::from_millis(150), "populated 0\n");

        let rounds = kill_until_empty(&group, INTERVAL);

        assert_eq!(fs::read_to_string(&events).unwrap(), "populated 0\n");
        assert!(rounds > 1, "{rounds}");
        assert_eq!(
            fs::read_to_string(tmp.path().join("job-abc/cgroup.kill")).unwrap(),
            "1"
        );
        flip.join().unwrap();
    }

    #[test]
    fn kill_until_empty_treats_a_vanished_group_as_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let group = plain_group(tmp.path());
        fs::remove_dir_all(tmp.path().join("job-abc")).unwrap();
        assert_eq!(kill_until_empty(&group, Duration::from_secs(60)), 1);
    }

    #[test]
    fn kill_until_empty_retries_errors_at_the_interval() {
        let tmp = tempfile::tempdir().unwrap();
        let group = plain_group(tmp.path());
        let events = tmp.path().join("job-abc/cgroup.events");
        fs::create_dir(&events).unwrap();
        let fix = later(&events, Duration::from_millis(150), "populated 0\n");

        let rounds = kill_until_empty(&group, Duration::from_millis(50));

        assert!((2..=10).contains(&rounds), "{rounds}");
        fix.join().unwrap();
    }
}
