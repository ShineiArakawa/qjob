//! Child process spawning, the only crate allowed to contain unsafe code.
//!
//! [`spawn`] forks a child that, before exec, joins a cgroup, starts a new session, pins its
//! CPUs, drops privileges, changes directory and opens its log files, in that order.

use std::collections::BTreeMap;
use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use nix::fcntl::{OFlag, open};
use nix::sched::{CpuSet, sched_setaffinity};
use nix::sys::signal::{SigSet, SigmaskHow, sigprocmask};
use nix::sys::stat::Mode;
use nix::unistd::{
    Gid, Pid, Uid, chdir, dup2_stderr, dup2_stdout, setgid, setgroups, setsid, setuid, write,
};
use rustix::process::{PidfdFlags, Signal};

/// User and groups the child switches to.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Credentials {
    /// User ID.
    pub uid: u32,
    /// Primary group ID.
    pub gid: u32,
    /// Supplementary group IDs.
    pub groups: Vec<u32>,
}

/// Destination of the child's stdout or stderr.
#[derive(Clone, Debug)]
pub enum Output {
    /// `/dev/null`.
    Null,
    /// The parent's descriptor.
    Inherit,
    /// A pipe whose read end is the matching field of the returned [`Child`].
    Piped,
    /// Opened in the child after the privilege drop with `O_WRONLY | O_CREAT | O_TRUNC` and
    /// mode 0600 (before the umask), so only the child's user may read it.
    File(PathBuf),
}

/// Everything [`spawn`] needs to start a child.
#[derive(Clone, Debug)]
pub struct SpawnSpec {
    /// Program to run, searched in the `PATH` of `env` when it has no slash.
    pub program: OsString,
    /// Arguments after the program name.
    pub args: Vec<OsString>,
    /// The child's whole environment; nothing is inherited from the parent.
    pub env: BTreeMap<OsString, OsString>,
    /// Working directory, entered after the privilege drop.
    pub cwd: Option<PathBuf>,
    /// `cgroup.procs` of the cgroup the child joins before exec.
    pub cgroup_procs: Option<PathBuf>,
    /// Whether the child calls `setsid`.
    pub new_session: bool,
    /// CPUs the child is pinned to.
    pub cpu_affinity: Option<Vec<u32>>,
    /// User and groups to drop to; requires root.
    pub credentials: Option<Credentials>,
    /// Where fd 1 goes.
    pub stdout: Output,
    /// Where fd 2 goes.
    pub stderr: Output,
}

/// Starts a child as `spec` describes, with stdin on `/dev/null` and an empty signal mask.
///
/// # Errors
///
/// Fails before fork on invalid input (an empty or out-of-range CPU list, a NUL byte) or when
/// `cgroup_procs` cannot be opened, and after fork with the errno of the first failing pre-exec
/// step or of exec. No child is left behind in either case.
pub fn spawn(spec: &SpawnSpec) -> io::Result<Child> {
    let plan = ChildPlan::prepare(spec)?;
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .envs(&spec.env)
        .stdin(Stdio::null())
        .stdout(stdio(&spec.stdout))
        .stderr(stdio(&spec.stderr));
    install_pre_exec(&mut command, plan);
    command.spawn()
}

/// Opens a pidfd for `pid`.
///
/// # Errors
///
/// Fails when `pid` is 0 or beyond `i32`, or when no such process exists.
pub fn pidfd_open(pid: u32) -> io::Result<OwnedFd> {
    let pid = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| invalid_input("PID out of range"))?;
    Ok(rustix::process::pidfd_open(pid, PidfdFlags::empty())?)
}

/// Sends `signal`, a raw signal number such as 15, to the process behind `pidfd`.
///
/// # Errors
///
/// Fails with [`io::ErrorKind::InvalidInput`] for 0, real-time and unknown signal numbers, and
/// with the kernel's error when the process has exited or may not be signalled.
pub fn pidfd_send_signal(pidfd: BorrowedFd<'_>, signal: i32) -> io::Result<()> {
    let signal = Signal::from_named_raw(signal).ok_or_else(|| invalid_input("unknown signal"))?;
    Ok(rustix::process::pidfd_send_signal(pidfd, signal)?)
}

/// Registers `plan` to run in the child between fork and exec.
#[allow(unsafe_code)]
fn install_pre_exec(command: &mut Command, plan: ChildPlan) {
    // SAFETY: `ChildPlan::apply` is async-signal-safe: it only makes system calls on values
    // prepared before fork, and it neither allocates, takes locks nor panics.
    unsafe {
        command.pre_exec(move || plan.apply());
    }
}

fn stdio(output: &Output) -> Stdio {
    match output {
        Output::Inherit => Stdio::inherit(),
        Output::Piped => Stdio::piped(),
        Output::Null | Output::File(_) => Stdio::null(),
    }
}

fn invalid_input(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| invalid_input("path contains NUL"))
}

/// The pre-exec steps, with every value they need computed before fork.
struct ChildPlan {
    signal_mask: SigSet,
    cgroup_procs: Option<OwnedFd>,
    new_session: bool,
    cpus: Option<CpuSet>,
    ids: Option<Ids>,
    cwd: Option<CString>,
    logs: Logs,
}

struct Ids {
    groups: Vec<Gid>,
    gid: Gid,
    uid: Uid,
}

enum Logs {
    Separate {
        stdout: Option<CString>,
        stderr: Option<CString>,
    },
    /// Both streams name one file, opened once so that they share the offset.
    Shared(CString),
}

impl ChildPlan {
    fn prepare(spec: &SpawnSpec) -> io::Result<Self> {
        let cpus = spec.cpu_affinity.as_deref().map(cpu_set).transpose()?;
        let ids = spec.credentials.as_ref().map(|credentials| Ids {
            groups: credentials
                .groups
                .iter()
                .copied()
                .map(Gid::from_raw)
                .collect(),
            gid: Gid::from_raw(credentials.gid),
            uid: Uid::from_raw(credentials.uid),
        });
        let cwd = spec.cwd.as_deref().map(c_path).transpose()?;
        let logs = match (&spec.stdout, &spec.stderr) {
            (Output::File(stdout), Output::File(stderr)) if stdout == stderr => {
                Logs::Shared(c_path(stdout)?)
            }
            (stdout, stderr) => Logs::Separate {
                stdout: log_path(stdout)?,
                stderr: log_path(stderr)?,
            },
        };
        let cgroup_procs = spec
            .cgroup_procs
            .as_deref()
            .map(|path| open(path, OFlag::O_WRONLY | OFlag::O_CLOEXEC, Mode::empty()))
            .transpose()?;
        Ok(Self {
            signal_mask: SigSet::empty(),
            cgroup_procs,
            new_session: spec.new_session,
            cpus,
            ids,
            cwd,
            logs,
        })
    }

    /// Runs in the forked child, so it must stay async-signal-safe.
    fn apply(&self) -> io::Result<()> {
        sigprocmask(SigmaskHow::SIG_SETMASK, Some(&self.signal_mask), None)?;
        if let Some(procs) = &self.cgroup_procs {
            write(procs, b"0")?;
        }
        if self.new_session {
            setsid()?;
        }
        if let Some(cpus) = &self.cpus {
            sched_setaffinity(Pid::from_raw(0), cpus)?;
        }
        if let Some(ids) = &self.ids {
            setgroups(&ids.groups)?;
            setgid(ids.gid)?;
            setuid(ids.uid)?;
        }
        if let Some(cwd) = &self.cwd {
            chdir(cwd.as_c_str())?;
        }
        match &self.logs {
            Logs::Shared(path) => {
                let log = open_log(path)?;
                dup2_stdout(&log)?;
                dup2_stderr(&log)?;
            }
            Logs::Separate { stdout, stderr } => {
                if let Some(path) = stdout {
                    dup2_stdout(open_log(path)?)?;
                }
                if let Some(path) = stderr {
                    dup2_stderr(open_log(path)?)?;
                }
            }
        }
        Ok(())
    }
}

fn cpu_set(cpus: &[u32]) -> io::Result<CpuSet> {
    if cpus.is_empty() {
        return Err(invalid_input("empty CPU list"));
    }
    let mut set = CpuSet::new();
    for &cpu in cpus {
        usize::try_from(cpu)
            .ok()
            .and_then(|cpu| set.set(cpu).ok())
            .ok_or_else(|| invalid_input("CPU ID out of range"))?;
    }
    Ok(set)
}

fn log_path(output: &Output) -> io::Result<Option<CString>> {
    match output {
        Output::File(path) => c_path(path).map(Some),
        Output::Null | Output::Inherit | Output::Piped => Ok(None),
    }
}

fn open_log(path: &CString) -> nix::Result<OwnedFd> {
    open(
        path.as_c_str(),
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_TRUNC | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
}
