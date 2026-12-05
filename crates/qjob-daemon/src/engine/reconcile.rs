//! Reconciling the database with the supervisors that actually run (design §7.6).

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context;
use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::{Pid, getpgrp, getpid};
use qjob_core::job::{JobId, JobStatus};
use qjob_db::{JobRow, active_jobs};
use qjob_spawn::pidfd_open;
use qjob_supervisor::cgroup::{JobCgroup, list_job_groups};
use qjob_supervisor::procfs::{boot_id, process_start_time};
use qjob_supervisor::protocol::{SUPERVISOR_FILE, SupervisorRecord, read_json};
use tracing::{info, warn};

use super::{CgroupRoot, Engine, has_exited};

/// Time from the start of a pass (or a collect) within which killed cgroups must empty.
pub(super) const EMPTY_WAIT: Duration = Duration::from_secs(2);

impl Engine {
    /// Matches the database's running and cancelling jobs with their supervisors (design §7.6).
    ///
    /// A live supervisor is watched again, and sent SIGTERM again if its job is cancelling; the
    /// other jobs are collected. Jobs already watched are left alone, so a pass may run at any
    /// time. Job directories and job cgroups of jobs that are not active are then removed, and
    /// exited supervisors that no thread waited for are reaped.
    ///
    /// The waits for killed cgroups to empty share one two-second deadline per pass; after it, a
    /// group is checked once and, if still populated, left for the next pass. Removing a group
    /// that has emptied may still retry briefly while it is busy.
    ///
    /// # Errors
    ///
    /// Fails when the active jobs cannot be read; problems with single jobs are logged.
    pub async fn reconcile(&mut self) -> anyhow::Result<()> {
        self.reap_strays();
        let active = active_jobs(&self.deps.pool)
            .await
            .context("reading the active jobs")?;
        let deadline = Instant::now() + EMPTY_WAIT;
        for job in &active {
            if !self.watched.contains_key(&job.id) {
                self.reconcile_job(job, deadline).await;
            }
        }
        let keep: HashSet<JobId> = active
            .into_iter()
            .map(|job| job.id)
            .chain(self.watched.keys().cloned())
            .collect();
        let jobs = self.deps.state_dir.join("jobs");
        let cgroup = self.deps.cgroup.as_ref().map(|root| root.path.clone());
        tokio::task::spawn_blocking(move || {
            remove_leftovers(&jobs, cgroup.as_deref(), &keep, deadline);
        })
        .await
        .context("removing leftovers")
    }

    async fn reconcile_job(&mut self, job: &JobRow, deadline: Instant) {
        let dir = self.job_dir(&job.id);
        let liveness = tokio::task::spawn_blocking(move || supervisor_liveness(&dir))
            .await
            .unwrap_or_else(|error| Liveness::Unknown(io::Error::other(error)));
        match liveness {
            Liveness::Alive(pidfd) => {
                info!(job = %job.id, "re-attached to the running supervisor");
                self.watch(&job.id, pidfd, None);
                if job.status == JobStatus::Cancelling {
                    self.cancel(&job.id);
                }
            }
            Liveness::Gone(why) => {
                info!(job = %job.id, "the supervisor is gone: {why}");
                if let Err(error) = self.collect_by(&job.id, deadline).await {
                    warn!(job = %job.id, "cannot record the end of the job: {error:#}");
                }
            }
            Liveness::Unknown(error) => {
                warn!(job = %job.id, "cannot tell whether the supervisor runs: {error}");
            }
        }
    }

    /// Stops what a job without supervisor and result left running; `true` once nothing is left.
    ///
    /// Without a cgroup, the job process comes from `supervisor.json`. A missing one, or one
    /// that is not valid JSON, names none; one that cannot be read now gives `false`.
    pub(super) async fn stop_lost(&self, id: &JobId, dir: &Path, deadline: Instant) -> bool {
        let cgroup = self.deps.cgroup.as_ref().map(|root| root.path.clone());
        let (id, dir) = (id.clone(), dir.to_owned());
        tokio::task::spawn_blocking(move || {
            if let Some(root) = cgroup {
                return stop_group(&root, &id, deadline);
            }
            match read_json::<SupervisorRecord>(&dir, SUPERVISOR_FILE) {
                Ok(record) => record.is_none_or(|record| kill_job_group(&id, &record)),
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    warn!(job = %id, "ignoring {SUPERVISOR_FILE}: {error}");
                    true
                }
                Err(error) => {
                    warn!(job = %id, "cannot read {SUPERVISOR_FILE}: {error}");
                    false
                }
            }
        })
        .await
        .unwrap_or_else(|error| {
            warn!("stopping the leftovers failed: {error}");
            false
        })
    }
}

/// Returns the supervisor's pidfd if the supervisor still runs.
///
/// Opens the pidfd first and only then compares the boot ID and the start time, so a PID
/// reused in between cannot pass for the supervisor. Never sends a signal.
#[must_use]
pub fn attach(record: &SupervisorRecord) -> Option<OwnedFd> {
    match check_supervisor(record) {
        Liveness::Alive(pidfd) => Some(pidfd),
        Liveness::Gone(_) | Liveness::Unknown(_) => None,
    }
}

/// Stops the processes a lost job left; `true` once nothing of the job is left.
///
/// With a cgroup, kills the job's group, waits briefly for it to empty and removes it; `false`
/// while it is still populated. Without one, sends SIGKILL to the job's process group if
/// `record` names a job process that still runs in this boot with the recorded start time.
#[must_use]
pub fn stop_leftovers(
    cgroup: Option<&CgroupRoot>,
    job_id: &JobId,
    record: Option<&SupervisorRecord>,
) -> bool {
    match (cgroup, record) {
        (Some(root), _) => stop_group(&root.path, job_id, Instant::now() + EMPTY_WAIT),
        (None, Some(record)) => kill_job_group(job_id, record),
        (None, None) => true,
    }
}

/// Whether a recorded process still runs.
enum Liveness {
    /// It runs; its pidfd.
    Alive(OwnedFd),
    /// It has ended, or its PID now names another process.
    Gone(&'static str),
    /// It cannot be told now, for example for lack of file descriptors.
    Unknown(io::Error),
}

/// Reads `supervisor.json` in `dir` and checks the supervisor it names.
fn supervisor_liveness(dir: &Path) -> Liveness {
    match read_json::<SupervisorRecord>(dir, SUPERVISOR_FILE) {
        Ok(Some(record)) => check_supervisor(&record),
        Ok(None) => Liveness::Gone("no supervisor.json"),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            Liveness::Gone("unreadable supervisor.json")
        }
        Err(error) => Liveness::Unknown(error),
    }
}

fn check_supervisor(record: &SupervisorRecord) -> Liveness {
    if target(record.pid).is_none() {
        return Liveness::Gone("the recorded PID cannot be a supervisor");
    }
    identify(record.pid, record.start_time, &record.boot_id)
}

/// Opens a pidfd for `pid`, then checks that it is the process started at `start_time` in `boot`.
fn identify(pid: u32, start_time: u64, boot: &str) -> Liveness {
    let pidfd = match pidfd_open(pid) {
        Ok(pidfd) => pidfd,
        Err(error) if is_exhaustion(&error) => return Liveness::Unknown(error),
        Err(_) => return Liveness::Gone("no such process"),
    };
    match boot_id() {
        Ok(current) if current == boot => {}
        Ok(_) => return Liveness::Gone("recorded in another boot"),
        Err(error) => return Liveness::Unknown(error),
    }
    match process_start_time(pid) {
        Ok(Some(time)) if time == start_time => {}
        Ok(Some(_)) => return Liveness::Gone("the PID names another process"),
        Ok(None) => return Liveness::Gone("it has exited"),
        Err(error) => return Liveness::Unknown(error),
    }
    match has_exited(&pidfd) {
        Ok(false) => Liveness::Alive(pidfd),
        Ok(true) => Liveness::Gone("it has exited"),
        Err(errno) => Liveness::Unknown(errno.into()),
    }
}

/// Whether `error` says the system ran out of descriptors or memory, not that the process is gone.
fn is_exhaustion(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        matches!(
            Errno::from_raw(code),
            Errno::EMFILE | Errno::ENFILE | Errno::ENOMEM
        )
    })
}

/// `pid` as a signal target: above 1, within `i32` and not this process.
fn target(pid: u32) -> Option<Pid> {
    let pid = Pid::from_raw(i32::try_from(pid).ok().filter(|&pid| pid > 1)?);
    (pid != getpid()).then_some(pid)
}

/// The process group led by `pid`, unless signalling it could reach init or this process.
fn group_target(pid: u32) -> Option<Pid> {
    target(pid).filter(|&pid| pid != getpgrp())
}

/// Kills the job's cgroup and removes it once empty; `false` while it stays populated.
fn stop_group(root: &Path, id: &JobId, deadline: Instant) -> bool {
    let Some(group) = JobCgroup::open(root, id.as_str()) else {
        return true;
    };
    if let Err(error) = group.kill() {
        warn!(job = %id, "cannot kill the job's cgroup: {error}");
    }
    match group.wait_empty(deadline.saturating_duration_since(Instant::now())) {
        Ok(true) => {
            if let Err(error) = group.remove() {
                warn!(job = %id, "cannot remove the job's cgroup: {error}");
            }
            true
        }
        Ok(false) => false,
        Err(error) => {
            warn!(job = %id, "cannot read the job's cgroup: {error}");
            false
        }
    }
}

/// Sends SIGKILL to the job's process group if its leader is still the recorded process.
fn kill_job_group(id: &JobId, record: &SupervisorRecord) -> bool {
    let (Some(pid), Some(start_time)) = (record.job_pid, record.job_start_time) else {
        return true;
    };
    let Some(group) = group_target(pid) else {
        warn!(job = %id, pid, "not signalling the recorded job process group");
        return true;
    };
    match identify(pid, start_time, &record.boot_id) {
        Liveness::Alive(_pidfd) => match killpg(group, Signal::SIGKILL) {
            Ok(()) | Err(Errno::ESRCH) => {
                info!(job = %id, pid, "killed the job's process group");
                true
            }
            Err(errno) => {
                warn!(job = %id, pid, "cannot kill the job's process group: {errno}");
                false
            }
        },
        Liveness::Gone(_) => true,
        Liveness::Unknown(error) => {
            warn!(job = %id, pid, "cannot tell whether the job process runs: {error}");
            false
        }
    }
}

/// Removes the job directories and stops the job cgroups of jobs not in `keep`.
fn remove_leftovers(jobs: &Path, cgroup: Option<&Path>, keep: &HashSet<JobId>, deadline: Instant) {
    for id in job_dirs(jobs).into_iter().filter(|id| !keep.contains(id)) {
        let dir = jobs.join(id.as_str());
        warn!(job = %id, "removing the leftover directory {}", dir.display());
        match fs::remove_dir_all(&dir) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                warn!(job = %id, "cannot remove {}: {error}", dir.display());
            }
            _ => {}
        }
    }
    let Some(root) = cgroup else {
        return;
    };
    let groups = match list_job_groups(root) {
        Ok(groups) => groups,
        Err(error) => {
            warn!("cannot list the job cgroups in {}: {error}", root.display());
            return;
        }
    };
    let leftovers = groups
        .iter()
        .filter_map(|id| id.parse::<JobId>().ok())
        .filter(|id| !keep.contains(id));
    for id in leftovers {
        if stop_group(root, &id, deadline) {
            warn!(job = %id, "stopped a leftover cgroup");
        } else {
            warn!(job = %id, "a leftover cgroup is still populated, trying again later");
        }
    }
}

/// IDs of the job directories under `jobs`; other entries are ignored.
fn job_dirs(jobs: &Path) -> Vec<JobId> {
    let entries = match fs::read_dir(jobs) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            warn!("cannot list {}: {error}", jobs.display());
            return Vec::new();
        }
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use qjob_supervisor::cgroup::Controllers;

    use super::*;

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

        fn record(&self) -> SupervisorRecord {
            record(
                self.0.id(),
                process_start_time(self.0.id()).unwrap().unwrap(),
            )
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn record(pid: u32, start_time: u64) -> SupervisorRecord {
        SupervisorRecord {
            boot_id: boot_id().unwrap(),
            pid,
            start_time,
            job_pid: None,
            job_start_time: None,
        }
    }

    fn id() -> JobId {
        "0123456789ab".parse().unwrap()
    }

    #[test]
    fn attach_finds_a_live_process_of_this_boot() {
        let process = Sleeper::start();
        assert!(attach(&process.record()).is_some());

        let mut reused = process.record();
        reused.start_time += 1;
        assert!(attach(&reused).is_none());

        let mut rebooted = process.record();
        rebooted.boot_id = "00000000-0000-0000-0000-000000000000".into();
        assert!(attach(&rebooted).is_none());
    }

    #[test]
    fn attach_refuses_init_this_process_and_impossible_pids() {
        let me = std::process::id();
        let records = [
            record(0, 0),
            record(1, process_start_time(1).unwrap().unwrap()),
            record(me, process_start_time(me).unwrap().unwrap()),
            record(u32::try_from(i32::MAX).unwrap() + 1, 0),
            record(u32::MAX, 0),
        ];
        for record in &records {
            assert!(attach(record).is_none(), "{record:?}");
        }
    }

    #[test]
    fn attach_refuses_an_exited_process() {
        let mut process = Sleeper::start();
        let record = process.record();
        let pidfd = pidfd_open(process.0.id()).unwrap();
        process.0.kill().unwrap();
        let mut fds = [PollFd::new(pidfd.as_fd(), PollFlags::POLLIN)];
        poll(&mut fds, PollTimeout::from(10_000u16)).unwrap();
        // Not reaped yet: the PID and its start time still match, only the pidfd tells.
        assert_eq!(
            process_start_time(record.pid).unwrap(),
            Some(record.start_time)
        );
        assert!(attach(&record).is_none());
    }

    #[test]
    fn signal_targets_spare_init_and_this_process() {
        let me = std::process::id();
        let my_group = u32::try_from(getpgrp().as_raw()).unwrap();
        for pid in [0, 1, me, u32::try_from(i32::MAX).unwrap() + 1] {
            assert_eq!(target(pid), None, "{pid}");
            assert_eq!(group_target(pid), None, "{pid}");
        }
        assert_eq!(group_target(my_group), None);
        let process = Sleeper::start();
        let pid = process.0.id();
        let expected = Pid::from_raw(i32::try_from(pid).unwrap());
        assert_eq!(group_target(pid), Some(expected));
    }

    #[test]
    fn nothing_to_stop_is_stopped() {
        let mut record = record(1, 0);
        assert!(stop_leftovers(None, &id(), None));
        assert!(stop_leftovers(None, &id(), Some(&record)));
        record.job_pid = Some(1);
        record.job_start_time = Some(0);
        assert!(stop_leftovers(None, &id(), Some(&record)));

        let tmp = tempfile::tempdir().unwrap();
        let root = CgroupRoot {
            path: tmp.path().to_owned(),
            controllers: Controllers {
                cpuset: false,
                memory: false,
            },
        };
        assert!(stop_leftovers(Some(&root), &id(), None));
    }
}
