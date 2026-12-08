//! cgroup v2 operations for per-job groups.
//!
//! Layout under the delegated root: `holder/`, `supervisor/` and one `job-<id>/` per job.
//! Everything is plain file I/O, so the functions also work on an ordinary directory tree.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use qjob_spawn::{pidfd_open, pidfd_send_signal};

/// Which of the controllers qjob needs are enabled for the job groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controllers {
    /// The `cpuset` controller is available.
    pub cpuset: bool,
    /// The `memory` controller is available.
    pub memory: bool,
}

/// Name of the group that holds the supervisor processes.
pub const SUPERVISOR_GROUP: &str = "supervisor";
/// Name of the group that holds the unit's resident process.
pub const HOLDER_GROUP: &str = "holder";
/// Where the cgroup file systems of a host are mounted.
pub const SYS_FS_CGROUP: &str = "/sys/fs/cgroup";

const JOB_PREFIX: &str = "job-";
/// How often a group without `cgroup.kill` is searched for members that were not there before.
const KILL_PASSES: u32 = 16;
/// How many members of a group without `cgroup.kill` are held open and signalled at a time.
const KILL_BATCH: usize = 64;

/// A host's cgroup v2 hierarchy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hierarchy {
    /// Where it is mounted.
    pub mount: PathBuf,
    /// The controllers it offers. Those that cgroup v1 holds are missing.
    pub controllers: Controllers,
}

/// Finds the cgroup v2 hierarchy below `base`, which is [`SYS_FS_CGROUP`] on a real host.
///
/// systemd mounts it at `base` itself, or at `base/unified` in its hybrid setup, where cgroup
/// v1 keeps the controllers. `None` when neither is a cgroup v2 directory.
#[must_use]
pub fn find_v2(base: &Path) -> Option<Hierarchy> {
    [base.to_path_buf(), base.join("unified")]
        .into_iter()
        .find_map(|mount| {
            let offered = fs::read_to_string(mount.join("cgroup.controllers")).ok()?;
            Some(Hierarchy {
                mount,
                controllers: parse_controllers(&offered),
            })
        })
}

/// Writes `data` to an existing file (or creates it when `create`), naming the path on error.
fn write_file(path: &Path, data: &str, create: bool) -> io::Result<()> {
    let result = OpenOptions::new()
        .write(true)
        .create(create)
        .truncate(create)
        .open(path)
        .and_then(|mut f| f.write_all(data.as_bytes()));
    result.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Reads a file, mapping a missing file to `None`.
fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    }
}

/// Finds the value of `key` in a flat-keyed file such as `memory.events`.
fn flat_value(text: &str, key: &str) -> io::Result<Option<u64>> {
    text.lines()
        .filter_map(|l| l.split_once(' '))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| {
            v.trim().parse().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("bad value for {key}: {v:?}"),
                )
            })
        })
        .transpose()
}

/// Reports a controller as available only if it appears as a whole word.
fn parse_controllers(subtree_control: &str) -> Controllers {
    let has = |name: &str| subtree_control.split_ascii_whitespace().any(|w| w == name);
    Controllers {
        cpuset: has("cpuset"),
        memory: has("memory"),
    }
}

/// Whether a failure to enable a controller only says that the cgroup cannot have it.
///
/// The kernel answers `ENOENT` for a controller missing from `cgroup.controllers`. Any other
/// error, such as `EACCES`, `EROFS` or `EBUSY` (a process in the group itself), means the
/// group cannot be set up.
fn controller_unavailable(error: &io::Error) -> bool {
    error.raw_os_error() == Some(nix::libc::ENOENT)
}

/// Enables `cpuset` and `memory` in `root` and creates `supervisor/`.
///
/// Each controller is written separately because one unavailable controller fails
/// the whole write. A controller the group cannot have is skipped; availability is judged
/// from the file content read back.
///
/// # Errors
/// Fails if enabling a controller fails for another reason (the message names the controller),
/// if `root` has no readable `cgroup.subtree_control`, or if `supervisor/` cannot be created.
pub fn prepare_root(root: &Path) -> io::Result<Controllers> {
    let control = root.join("cgroup.subtree_control");
    for name in ["cpuset", "memory"] {
        let enabled = OpenOptions::new()
            .write(true)
            .open(&control)
            .and_then(|mut file| file.write_all(format!("+{name}").as_bytes()));
        match enabled {
            Err(e) if !controller_unavailable(&e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!(
                        "cannot enable the {name} controller in {}: {e}",
                        control.display()
                    ),
                ));
            }
            _ => {}
        }
    }
    let content = fs::read_to_string(&control)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", control.display())))?;
    match fs::create_dir(root.join(SUPERVISOR_GROUP)) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    Ok(parse_controllers(&content))
}

/// Checks that `root` can take jobs: `supervisor/cgroup.procs` exists and `holder/` is populated.
///
/// An empty `holder/` means that the unit's resident process is gone and systemd is about to
/// stop the unit and everything in it.
///
/// # Errors
/// Names the file that is missing or shows the holder gone.
pub fn check_ready(root: &Path) -> io::Result<()> {
    let procs = root.join(SUPERVISOR_GROUP).join("cgroup.procs");
    fs::metadata(&procs)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", procs.display())))?;
    let events = root.join(HOLDER_GROUP).join("cgroup.events");
    let Some(text) = read_optional(&events)? else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} does not exist", events.display()),
        ));
    };
    if flat_value(&text, "populated")? == Some(1) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} shows no holder process",
            events.display()
        )))
    }
}

/// Whether `error` says that the process has ended.
fn is_gone(error: &io::Error) -> bool {
    error.raw_os_error() == Some(nix::libc::ESRCH)
}

/// Adds the PIDs in `cgroup.procs` of `group` and of the groups below it to `pids`.
///
/// A process of another PID namespace is listed as 0 and left out. A group below `group` that
/// is removed meanwhile is passed over.
fn collect_procs(group: &Path, pids: &mut Vec<u32>) -> io::Result<()> {
    let procs = group.join("cgroup.procs");
    let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", procs.display()));
    for line in fs::read_to_string(&procs).map_err(named)?.lines() {
        match line.trim().parse::<u32>() {
            Ok(0) => {}
            Ok(pid) => pids.push(pid),
            Err(_) => {
                let bad = io::Error::new(io::ErrorKind::InvalidData, format!("bad PID {line:?}"));
                return Err(named(bad));
            }
        }
    }
    for entry in fs::read_dir(group)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            match collect_procs(&entry.path(), pids) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                collected => collected?,
            }
        }
    }
    Ok(())
}

/// Formats CPU numbers as a cpuset list, e.g. `[0, 1, 2, 3, 8]` as `"0-3,8"`.
#[must_use]
pub fn format_cpu_list(cpus: &[u32]) -> String {
    let mut sorted = cpus.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut iter = sorted.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.next_if_eq(&(end + 1)).is_some() {
            end += 1;
        }
        parts.push(if end == start {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
    }
    parts.join(",")
}

/// Returns the directory name of a job's group, `job-<id>`.
///
/// The id is not validated here; [`JobCgroup::create`] and [`JobCgroup::open`] do that.
#[must_use]
pub fn job_group_name(job_id: &str) -> String {
    format!("{JOB_PREFIX}{job_id}")
}

/// Whether `id` is non-empty ASCII letters and digits only, so it cannot leave `root`.
fn valid_job_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Lists the ids of the `job-*` directories under `root`, sorted.
///
/// # Errors
/// Fails if `root` cannot be read.
pub fn list_job_groups(root: &Path) -> io::Result<Vec<String>> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(id) = entry.file_name().to_string_lossy().strip_prefix(JOB_PREFIX) {
            ids.push(id.to_owned());
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

/// A job's cgroup directory.
#[derive(Debug)]
pub struct JobCgroup {
    path: PathBuf,
}

impl JobCgroup {
    /// Creates `root/job-<id>` and writes the CPU and memory limits.
    ///
    /// Limits of a controller that is not in `ctl` are skipped. The memory settings are
    /// written only when `mem_limit_mb` is set: `memory.max`, `memory.swap.max` = 0 and
    /// `memory.oom.group` = 1. Without a limit the group gets no memory setting at all.
    ///
    /// # Errors
    /// `InvalidInput` for an id that is empty or not ASCII alphanumeric, `AlreadyExists` if
    /// the group exists. If a limit cannot be written, the directory is removed again.
    pub fn create(
        root: &Path,
        job_id: &str,
        cpus: &[u32],
        mem_limit_mb: Option<u32>,
        ctl: Controllers,
    ) -> io::Result<Self> {
        if !valid_job_id(job_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid job id {job_id:?}"),
            ));
        }
        let path = root.join(job_group_name(job_id));
        fs::create_dir(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let group = Self { path };
        if let Err(e) = group.write_limits(cpus, mem_limit_mb, ctl) {
            let _ = fs::remove_dir(&group.path);
            return Err(e);
        }
        Ok(group)
    }

    fn write_limits(
        &self,
        cpus: &[u32],
        mem_limit_mb: Option<u32>,
        ctl: Controllers,
    ) -> io::Result<()> {
        if ctl.cpuset {
            self.write("cpuset.cpus", &format_cpu_list(cpus))?;
        }
        if let (true, Some(mb)) = (ctl.memory, mem_limit_mb) {
            self.write("memory.max", &(u64::from(mb) * 1024 * 1024).to_string())?;
            self.write("memory.swap.max", "0")?;
            self.write("memory.oom.group", "1")?;
        }
        Ok(())
    }

    fn write(&self, file: &str, data: &str) -> io::Result<()> {
        write_file(&self.path.join(file), data, true)
    }

    /// Opens an existing group; `None` if it does not exist or the id is not valid.
    #[must_use]
    pub fn open(root: &Path, job_id: &str) -> Option<Self> {
        if !valid_job_id(job_id) {
            return None;
        }
        let path = root.join(job_group_name(job_id));
        path.is_dir().then_some(Self { path })
    }

    /// Path of the group's `cgroup.procs`.
    #[must_use]
    pub fn procs_path(&self) -> PathBuf {
        self.path.join("cgroup.procs")
    }

    /// Kills every process in the group and in the groups below it.
    ///
    /// Writes 1 to `cgroup.kill`. A kernel before 5.14 has no such file: there the group is
    /// frozen, each member is sent SIGKILL and the group is thawed again.
    ///
    /// # Errors
    /// Fails if the file cannot be written or, without the file, if the members cannot be
    /// listed or one of them cannot be killed. The other members are killed all the same.
    pub fn kill(&self) -> io::Result<()> {
        match write_file(&self.path.join("cgroup.kill"), "1", false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.kill_members(),
            written => written,
        }
    }

    /// [`JobCgroup::kill`] without `cgroup.kill`.
    ///
    /// A frozen member neither forks nor exits by itself, so the members read from
    /// `cgroup.procs` are still there when they are signalled. A fork under way while the
    /// group freezes can still add a process, so the members are read again until none is new.
    /// Without `cgroup.freeze` they are killed unfrozen; callers kill again until the group is
    /// empty.
    fn kill_members(&self) -> io::Result<()> {
        let freeze = self.path.join("cgroup.freeze");
        let frozen = write_file(&freeze, "1", false).is_ok();
        let killed = self.signal_members();
        if frozen {
            // A killed process dies frozen or not; this is for one that could not be killed.
            let _ = write_file(&freeze, "0", false);
        }
        killed
    }

    /// Sends SIGKILL to every member, and to those that appear meanwhile; returns the first
    /// error once all are signalled.
    fn signal_members(&self) -> io::Result<()> {
        let mut seen = HashSet::new();
        let mut result = Ok(());
        for _ in 0..KILL_PASSES {
            let mut fresh = self.members()?;
            fresh.retain(|pid| seen.insert(*pid));
            if fresh.is_empty() {
                break;
            }
            for batch in fresh.chunks(KILL_BATCH) {
                result = result.and(self.signal_batch(batch));
            }
        }
        result
    }

    /// Sends SIGKILL to those of `pids` that are members.
    ///
    /// A PID read from `cgroup.procs` may name another process by now. So a pidfd is opened
    /// first, which keeps to the process that has the PID at that moment; if the PID is listed
    /// after that, this process is a member.
    fn signal_batch(&self, pids: &[u32]) -> io::Result<()> {
        let mut result = Ok(());
        let mut pidfds = Vec::with_capacity(pids.len());
        for &pid in pids {
            match pidfd_open(pid) {
                Ok(pidfd) => pidfds.push((pid, pidfd)),
                Err(e) if is_gone(&e) => {}
                Err(e) => {
                    result = Err(io::Error::new(e.kind(), format!("pidfd_open({pid}): {e}")));
                    break;
                }
            }
        }
        let members: HashSet<u32> = self.members()?.into_iter().collect();
        for (pid, pidfd) in pidfds.iter().filter(|(pid, _)| members.contains(pid)) {
            match pidfd_send_signal(pidfd.as_fd(), nix::libc::SIGKILL) {
                Err(e) if !is_gone(&e) => {
                    let error = io::Error::new(e.kind(), format!("cannot kill process {pid}: {e}"));
                    result = result.and(Err(error));
                }
                _ => {}
            }
        }
        result
    }

    /// PIDs of the processes in the group and in the groups below it.
    fn members(&self) -> io::Result<Vec<u32>> {
        let mut pids = Vec::new();
        collect_procs(&self.path, &mut pids)?;
        Ok(pids)
    }

    /// Waits until `cgroup.events` says `populated 0`; `false` on timeout.
    ///
    /// A missing `cgroup.events` (the group is gone) counts as empty.
    /// A zero `timeout` checks once.
    ///
    /// # Errors
    /// Fails if `cgroup.events` cannot be read.
    pub fn wait_empty(&self, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + timeout;
        let mut pause = Duration::from_millis(10);
        loop {
            let empty = match read_optional(&self.path.join("cgroup.events"))? {
                None => true,
                Some(text) => text.lines().any(|l| l.trim() == "populated 0"),
            };
            let now = Instant::now();
            if empty {
                return Ok(true);
            }
            if now >= deadline {
                return Ok(false);
            }
            std::thread::sleep(pause.min(deadline - now));
            pause = (pause * 2).min(Duration::from_millis(100));
        }
    }

    /// Number of OOM kills (`oom_kill` in `memory.events`); 0 if the file is missing.
    ///
    /// # Errors
    /// Fails on read errors or a malformed number.
    pub fn oom_kills(&self) -> io::Result<u64> {
        match read_optional(&self.path.join("memory.events"))? {
            None => Ok(0),
            Some(text) => Ok(flat_value(&text, "oom_kill")?.unwrap_or(0)),
        }
    }

    /// Memory in use by the job, `anon + shmem` of `memory.stat`; `None` if unavailable.
    ///
    /// # Errors
    /// Fails on read errors or a malformed number.
    pub fn sample_mem_bytes(&self) -> io::Result<Option<u64>> {
        let Some(text) = read_optional(&self.path.join("memory.stat"))? else {
            return Ok(None);
        };
        let anon = flat_value(&text, "anon")?;
        let shmem = flat_value(&text, "shmem")?;
        Ok(match (anon, shmem) {
            (None, None) => None,
            (a, s) => Some(a.unwrap_or(0).saturating_add(s.unwrap_or(0))),
        })
    }

    /// Removes the group directory, retrying briefly while it is busy; a missing one is fine.
    ///
    /// # Errors
    /// Fails if `rmdir` keeps failing.
    pub fn remove(self) -> io::Result<()> {
        const EBUSY: i32 = 16;
        const ATTEMPTS: u32 = 20;
        for attempt in 1..=ATTEMPTS {
            match fs::remove_dir(&self.path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) if e.raw_os_error() == Some(EBUSY) && attempt < ATTEMPTS => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("{}: {e}", self.path.display()),
                    ));
                }
            }
        }
        unreachable!("the last attempt returns")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    const BOTH: Controllers = Controllers {
        cpuset: true,
        memory: true,
    };

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn format_cpu_list_ranges() {
        assert_eq!(format_cpu_list(&[]), "");
        assert_eq!(format_cpu_list(&[5]), "5");
        assert_eq!(format_cpu_list(&[0, 1, 2, 3, 8]), "0-3,8");
        assert_eq!(format_cpu_list(&[3, 1, 2]), "1-3");
        assert_eq!(format_cpu_list(&[2, 2, 3]), "2-3");
    }

    #[test]
    fn create_writes_limits() {
        let tmp = tempfile::tempdir().unwrap();
        let g = JobCgroup::create(tmp.path(), "abc", &[0, 1, 4], Some(64), BOTH).unwrap();
        let dir = tmp.path().join("job-abc");
        assert_eq!(read(&dir.join("cpuset.cpus")), "0-1,4");
        assert_eq!(read(&dir.join("memory.max")), "67108864");
        assert_eq!(read(&dir.join("memory.swap.max")), "0");
        assert_eq!(read(&dir.join("memory.oom.group")), "1");
        assert_eq!(g.procs_path(), dir.join("cgroup.procs"));
    }

    #[test]
    fn create_large_limit_does_not_overflow() {
        let tmp = tempfile::tempdir().unwrap();
        JobCgroup::create(tmp.path(), "big", &[0], Some(u32::MAX), BOTH).unwrap();
        let expected = u64::from(u32::MAX) * 1024 * 1024;
        assert_eq!(
            read(&tmp.path().join("job-big/memory.max")),
            expected.to_string()
        );
    }

    #[test]
    fn create_skips_unavailable_controllers() {
        let tmp = tempfile::tempdir().unwrap();
        let none = Controllers {
            cpuset: false,
            memory: false,
        };
        JobCgroup::create(tmp.path(), "a", &[0], Some(64), none).unwrap();
        assert_eq!(fs::read_dir(tmp.path().join("job-a")).unwrap().count(), 0);

        let cpuset_only = Controllers {
            cpuset: true,
            memory: false,
        };
        JobCgroup::create(tmp.path(), "c", &[0], Some(64), cpuset_only).unwrap();
        assert!(tmp.path().join("job-c/cpuset.cpus").exists());
        assert!(!tmp.path().join("job-c/memory.max").exists());

        JobCgroup::create(tmp.path(), "b", &[0], None, BOTH).unwrap();
        let b = tmp.path().join("job-b");
        for f in ["memory.max", "memory.swap.max", "memory.oom.group"] {
            assert!(!b.join(f).exists(), "{f}");
        }
    }

    #[test]
    fn create_rejects_existing_group() {
        let tmp = tempfile::tempdir().unwrap();
        JobCgroup::create(tmp.path(), "abc", &[0], None, BOTH).unwrap();
        let err = JobCgroup::create(tmp.path(), "abc", &[0], None, BOTH).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    }

    #[test]
    fn create_fails_for_missing_root() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_root = tmp.path().join("nope");
        assert!(JobCgroup::create(&missing_root, "x", &[0], None, BOTH).is_err());
        assert!(!missing_root.exists());
    }

    #[test]
    fn unsafe_job_ids_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        for id in ["../x", "a/b", "", "a.b", "a b", "é"] {
            let err = JobCgroup::create(&root, id, &[0], None, BOTH).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{id:?}");
            assert!(JobCgroup::open(&root, id).is_none(), "{id:?}");
        }
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn open_finds_only_existing_groups() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(JobCgroup::open(tmp.path(), "abc").is_none());
        JobCgroup::create(tmp.path(), "abc", &[0], None, BOTH).unwrap();
        assert!(JobCgroup::open(tmp.path(), "abc").is_some());
    }

    #[test]
    fn oom_kills_parses_events() {
        let tmp = tempfile::tempdir().unwrap();
        let g = JobCgroup::create(
            tmp.path(),
            "abc",
            &[0],
            None,
            Controllers {
                cpuset: false,
                memory: false,
            },
        )
        .unwrap();
        assert_eq!(g.oom_kills().unwrap(), 0);
        let events = tmp.path().join("job-abc/memory.events");
        fs::write(
            &events,
            "low 0\nhigh 0\nmax 22\noom 1\noom_kill 4\noom_group_kill 1\n",
        )
        .unwrap();
        assert_eq!(g.oom_kills().unwrap(), 4);
        fs::write(&events, "oom_group_kill 7\n").unwrap();
        assert_eq!(g.oom_kills().unwrap(), 0);
        fs::write(&events, "oom_kill x\n").unwrap();
        assert_eq!(g.oom_kills().unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn sample_adds_anon_and_shmem() {
        let tmp = tempfile::tempdir().unwrap();
        let g = JobCgroup::create(
            tmp.path(),
            "abc",
            &[0],
            None,
            Controllers {
                cpuset: false,
                memory: false,
            },
        )
        .unwrap();
        assert_eq!(g.sample_mem_bytes().unwrap(), None);
        let stat = tmp.path().join("job-abc/memory.stat");
        fs::write(&stat, "anon 1000\nanon_thp 99999\nfile 5000\nshmem 24\n").unwrap();
        assert_eq!(g.sample_mem_bytes().unwrap(), Some(1024));
        fs::write(&stat, "anon 1000\nfile 5000\n").unwrap();
        assert_eq!(g.sample_mem_bytes().unwrap(), Some(1000));
        fs::write(&stat, "file 5000\nanon_thp 1\n").unwrap();
        assert_eq!(g.sample_mem_bytes().unwrap(), None);
        fs::write(&stat, "anon -1\n").unwrap();
        assert_eq!(
            g.sample_mem_bytes().unwrap_err().kind(),
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn wait_empty_reads_events() {
        let tmp = tempfile::tempdir().unwrap();
        let g = JobCgroup::create(
            tmp.path(),
            "abc",
            &[0],
            None,
            Controllers {
                cpuset: false,
                memory: false,
            },
        )
        .unwrap();
        let events = tmp.path().join("job-abc/cgroup.events");
        fs::write(&events, "populated 1\nfrozen 0\n").unwrap();
        assert!(!g.wait_empty(Duration::ZERO).unwrap());
        assert!(!g.wait_empty(Duration::from_millis(50)).unwrap());
        fs::write(&events, "populated 0\nfrozen 0\n").unwrap();
        assert!(g.wait_empty(Duration::from_millis(50)).unwrap());
    }

    #[test]
    fn wait_empty_missing_events_counts_as_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let g = JobCgroup::create(
            tmp.path(),
            "abc",
            &[0],
            None,
            Controllers {
                cpuset: false,
                memory: false,
            },
        )
        .unwrap();
        assert!(g.wait_empty(Duration::ZERO).unwrap());
    }

    #[test]
    fn wait_empty_sees_a_later_change() {
        let tmp = tempfile::tempdir().unwrap();
        let g = JobCgroup::create(
            tmp.path(),
            "abc",
            &[0],
            None,
            Controllers {
                cpuset: false,
                memory: false,
            },
        )
        .unwrap();
        let events = tmp.path().join("job-abc/cgroup.events");
        fs::write(&events, "populated 1\n").unwrap();
        let t = std::thread::spawn({
            let events = events.clone();
            move || {
                std::thread::sleep(Duration::from_millis(60));
                fs::write(events, "populated 0\n").unwrap();
            }
        });
        assert!(g.wait_empty(Duration::from_secs(5)).unwrap());
        t.join().unwrap();
    }

    #[test]
    fn kill_writes_one() {
        let tmp = tempfile::tempdir().unwrap();
        let g = plain_group(tmp.path());
        fs::write(tmp.path().join("job-abc/cgroup.kill"), "").unwrap();
        g.kill().unwrap();
        assert_eq!(read(&tmp.path().join("job-abc/cgroup.kill")), "1");
    }

    /// A group without controllers in an ordinary directory.
    fn plain_group(root: &Path) -> JobCgroup {
        let none = Controllers {
            cpuset: false,
            memory: false,
        };
        JobCgroup::create(root, "abc", &[0], None, none).unwrap()
    }

    /// A process that only ends when it is killed.
    fn sleeper() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap()
    }

    /// The number of the signal that ended `child`.
    fn end_signal(mut child: std::process::Child) -> Option<i32> {
        std::os::unix::process::ExitStatusExt::signal(&child.wait().unwrap())
    }

    #[test]
    fn kill_without_cgroup_kill_signals_each_member_of_the_frozen_group() {
        let tmp = tempfile::tempdir().unwrap();
        let g = plain_group(tmp.path());
        let dir = tmp.path().join("job-abc");
        fs::create_dir(dir.join("nested")).unwrap();
        let (own, nested) = (sleeper(), sleeper());
        fs::write(dir.join("cgroup.procs"), format!("{}\n", own.id())).unwrap();
        fs::write(
            dir.join("nested/cgroup.procs"),
            format!("{}\n", nested.id()),
        )
        .unwrap();
        fs::write(dir.join("cgroup.freeze"), "0").unwrap();

        g.kill().unwrap();

        assert_eq!(end_signal(own), Some(nix::libc::SIGKILL));
        assert_eq!(end_signal(nested), Some(nix::libc::SIGKILL));
        assert_eq!(read(&dir.join("cgroup.freeze")), "0");
        assert!(!dir.join("cgroup.kill").exists());
    }

    #[test]
    fn kill_without_cgroup_kill_works_unfrozen_and_passes_over_the_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let g = plain_group(tmp.path());
        let dir = tmp.path().join("job-abc");
        let mut gone = sleeper();
        let gone_pid = gone.id();
        gone.kill().unwrap();
        gone.wait().unwrap();
        let member = sleeper();
        // 0 stands for a process of another PID namespace.
        let procs = format!("0\n{gone_pid}\n{}\n", member.id());
        fs::write(dir.join("cgroup.procs"), procs).unwrap();

        g.kill().unwrap();

        assert_eq!(end_signal(member), Some(nix::libc::SIGKILL));
        assert!(!dir.join("cgroup.freeze").exists());
    }

    #[test]
    fn kill_spares_a_process_that_is_no_longer_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let g = plain_group(tmp.path());
        let procs = tmp.path().join("job-abc/cgroup.procs");
        let mut bystander = sleeper();
        fs::write(&procs, "").unwrap();

        // Listed when first read, not listed once its pidfd is open.
        g.signal_batch(&[bystander.id()]).unwrap();

        assert!(bystander.try_wait().unwrap().is_none());
        fs::write(&procs, format!("{}\n", bystander.id())).unwrap();
        g.signal_batch(&[bystander.id()]).unwrap();
        assert_eq!(end_signal(bystander), Some(nix::libc::SIGKILL));
    }

    #[test]
    fn kill_without_cgroup_kill_reports_what_it_cannot_do() {
        let tmp = tempfile::tempdir().unwrap();
        let g = plain_group(tmp.path());
        let dir = tmp.path().join("job-abc");
        // No `cgroup.procs`: the group cannot be searched.
        let error = g.kill().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(error.to_string().contains("cgroup.procs"), "{error}");

        fs::write(dir.join("cgroup.procs"), "12x\n").unwrap();
        let error = g.kill().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);

        // PID 1 is not this user's to kill; the member listed after it is killed all the same.
        if !nix::unistd::geteuid().is_root() {
            let member = sleeper();
            fs::write(dir.join("cgroup.procs"), format!("1\n{}\n", member.id())).unwrap();
            let error = g.kill().unwrap_err().to_string();
            assert!(error.contains("cannot kill process 1"), "{error}");
            assert_eq!(end_signal(member), Some(nix::libc::SIGKILL));
        }

        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(g.kill().unwrap_err().kind(), ErrorKind::NotFound);
    }

    #[test]
    fn find_v2_looks_at_the_base_and_at_unified() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        assert_eq!(find_v2(base), None);
        assert_eq!(find_v2(&base.join("missing")), None);

        // systemd's hybrid setup: cgroup v2 without controllers next to the v1 hierarchies.
        fs::create_dir_all(base.join("unified")).unwrap();
        fs::create_dir_all(base.join("memory")).unwrap();
        fs::write(base.join("unified/cgroup.controllers"), "\n").unwrap();
        let hybrid = find_v2(base).unwrap();
        assert_eq!(hybrid.mount, base.join("unified"));
        assert_eq!(hybrid.controllers, parse_controllers(""));

        // Only cgroup v2.
        fs::write(
            base.join("cgroup.controllers"),
            "cpuset cpu io memory pids\n",
        )
        .unwrap();
        let unified = find_v2(base).unwrap();
        assert_eq!(unified.mount, base);
        assert_eq!(unified.controllers, BOTH);
    }

    #[test]
    fn remove_deletes_empty_directory_and_tolerates_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let g = JobCgroup::create(
            tmp.path(),
            "abc",
            &[0],
            None,
            Controllers {
                cpuset: false,
                memory: false,
            },
        )
        .unwrap();
        let g2 = JobCgroup::open(tmp.path(), "abc").unwrap();
        g.remove().unwrap();
        assert!(!tmp.path().join("job-abc").exists());
        g2.remove().unwrap();
    }

    #[test]
    fn list_job_groups_returns_sorted_ids() {
        let tmp = tempfile::tempdir().unwrap();
        for d in ["job-bbb", "job-aaa", "supervisor", "holder"] {
            fs::create_dir(tmp.path().join(d)).unwrap();
        }
        fs::write(tmp.path().join("job-file"), "").unwrap();
        assert_eq!(list_job_groups(tmp.path()).unwrap(), ["aaa", "bbb"]);
    }

    #[test]
    fn job_group_name_prefixes() {
        assert_eq!(job_group_name("abc"), "job-abc");
    }

    #[test]
    fn prepare_root_errors_without_a_cgroup() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(prepare_root(&tmp.path().join("missing")).is_err());
        assert!(prepare_root(tmp.path()).is_err());
        assert!(!tmp.path().join(SUPERVISOR_GROUP).exists());
    }

    #[test]
    fn only_enoent_means_a_controller_is_unavailable() {
        let os = io::Error::from_raw_os_error;
        assert!(controller_unavailable(&os(nix::libc::ENOENT)));
        for errno in [nix::libc::EACCES, nix::libc::EROFS, nix::libc::EBUSY] {
            assert!(!controller_unavailable(&os(errno)), "{errno}");
        }
        assert!(!controller_unavailable(&io::Error::other("no errno")));
    }

    #[test]
    fn prepare_root_fails_on_an_unwritable_subtree_control() {
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let control = tmp.path().join("cgroup.subtree_control");
        fs::write(&control, "").unwrap();
        fs::set_permissions(&control, fs::Permissions::from_mode(0o444)).unwrap();
        let error = prepare_root(tmp.path()).unwrap_err().to_string();
        assert!(error.contains("cpuset"), "{error}");
        assert!(error.contains(control.to_str().unwrap()), "{error}");
        assert!(error.contains("Permission denied"), "{error}");
        assert!(!tmp.path().join(SUPERVISOR_GROUP).exists());
    }

    #[test]
    fn check_ready_needs_the_supervisor_group_and_a_holder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let procs = root.join("supervisor/cgroup.procs");
        let events = root.join("holder/cgroup.events");
        let error = |root: &Path| check_ready(root).unwrap_err().to_string();
        assert!(error(root).contains(procs.to_str().unwrap()));
        fs::create_dir(root.join("supervisor")).unwrap();
        fs::write(&procs, "").unwrap();
        assert!(error(root).contains(events.to_str().unwrap()));
        fs::create_dir(root.join("holder")).unwrap();
        fs::write(&events, "populated 0\nfrozen 0\n").unwrap();
        assert!(error(root).contains(events.to_str().unwrap()));
        fs::write(&events, "populated 1\nfrozen 0\n").unwrap();
        check_ready(root).unwrap();
        assert!(error(&root.join("gone")).contains("gone"));
    }

    #[test]
    fn prepare_root_creates_supervisor_group() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("cgroup.subtree_control"), "cpuset memory").unwrap();
        prepare_root(tmp.path()).unwrap();
        assert!(tmp.path().join(SUPERVISOR_GROUP).is_dir());
        prepare_root(tmp.path()).unwrap();
    }

    #[test]
    fn parse_controllers_matches_whole_words() {
        let c = |cpuset, memory| Controllers { cpuset, memory };
        assert_eq!(parse_controllers("cpuset memory"), c(true, true));
        assert_eq!(parse_controllers("memory"), c(false, true));
        assert_eq!(parse_controllers("cpu io memory pids\n"), c(false, true));
        assert_eq!(parse_controllers(""), c(false, false));
        assert_eq!(parse_controllers("cpuset.foo"), c(false, false));
        assert_eq!(parse_controllers("memory_x cpuset"), c(true, false));
    }
}
