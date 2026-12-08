//! `qjob internal hold`: the resident process of the jobs unit (design §7.9).
//!
//! It keeps the unit and its cgroup alive. It must leave the unit's own cgroup for `holder/`:
//! controllers cannot be enabled for the job groups while a process sits in their parent.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use nix::sys::signal::{SigSet, Signal};
use qjob_supervisor::cgroup::{HOLDER_GROUP, SYS_FS_CGROUP, find_v2};
use sd_notify::NotifyState;

/// Body of `qjob internal hold`: moves itself into `holder/`, sends `READY=1` and waits for
/// SIGTERM or SIGINT, then exits 0.
///
/// Failures are reported on stderr and exit non-zero. Call it before any other thread starts:
/// the signals are blocked and waited for on the calling thread.
pub fn hold() -> ExitCode {
    match hold_until_signal() {
        Ok(_) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("qjob internal hold: {message}");
            ExitCode::FAILURE
        }
    }
}

fn hold_until_signal() -> Result<Signal, String> {
    let mut signals = SigSet::empty();
    signals.add(Signal::SIGTERM);
    signals.add(Signal::SIGINT);
    // Blocked before READY=1, so a stop right after it is not lost.
    signals
        .thread_block()
        .map_err(|error| format!("cannot block SIGTERM and SIGINT: {error}"))?;
    let own = fs::read_to_string("/proc/self/cgroup")
        .map_err(|error| format!("cannot read /proc/self/cgroup: {error}"))?;
    // Not at a fixed place: systemd's hybrid setup mounts cgroup v2 one directory further down.
    if let Some(v2) = find_v2(Path::new(SYS_FS_CGROUP))
        && let Some(procs) = holder_target(&own, &v2.mount)?
    {
        move_into(&procs)
            .map_err(|error| format!("cannot move into {}: {error}", procs.display()))?;
    }
    sd_notify::notify(&[NotifyState::Ready])
        .map_err(|error| format!("cannot notify systemd: {error}"))?;
    signals
        .wait()
        .map_err(|error| format!("cannot wait for a signal: {error}"))
}

/// Creates the group of `procs` if needed and writes this process's PID to `procs`.
fn move_into(procs: &Path) -> io::Result<()> {
    if let Some(group) = procs.parent() {
        match fs::create_dir(group) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
    }
    OpenOptions::new()
        .write(true)
        .open(procs)?
        .write_all(std::process::id().to_string().as_bytes())
}

/// The `cgroup.procs` of `holder/` below this process's cgroup v2 group, as named in
/// `/proc/self/cgroup`, with the hierarchy mounted at `cgroup_mount`.
///
/// `None` when the process is already in a `holder/` group, sits in the root group, or has no
/// cgroup v2 entry.
///
/// # Errors
///
/// Refuses a group path with a component other than a plain name, such as the `/..` prefix a
/// cgroup namespace can show, so that the target never leaves `cgroup_mount`.
pub fn holder_target(
    proc_self_cgroup: &str,
    cgroup_mount: &Path,
) -> Result<Option<PathBuf>, String> {
    let Some(group) = proc_self_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
    else {
        return Ok(None);
    };
    let group = Path::new(group.trim_end().trim_start_matches('/'));
    if !group
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(format!(
            "refusing the cgroup path /{}, which is not a plain path",
            group.display()
        ));
    }
    Ok(group
        .file_name()
        .filter(|name| *name != HOLDER_GROUP)
        .map(|_| {
            cgroup_mount
                .join(group)
                .join(HOLDER_GROUP)
                .join("cgroup.procs")
        }))
}
