//! Files exchanged between the daemon and a job's supervisor through its state directory.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// What the daemon asks the supervisor to run.
pub const SPEC_FILE: &str = "spec.json";
/// The supervisor's own identity and its job's.
pub const SUPERVISOR_FILE: &str = "supervisor.json";
/// How the job ended.
pub const RESULT_FILE: &str = "result.json";
/// The supervisor's log.
pub const LOG_FILE: &str = "supervisor.log";

/// Seconds a job gets between SIGTERM and the kill, unless the spec says otherwise.
pub const TERM_GRACE_SEC: u32 = 10;

fn default_grace() -> u32 {
    TERM_GRACE_SEC
}

/// Cgroup v2 delegation for the job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CgroupSpec {
    /// Directory under which the job's cgroup is created.
    pub root: PathBuf,
    /// Whether to restrict the cpuset.
    pub cpuset: bool,
    /// Whether to restrict memory.
    pub memory: bool,
}

/// Everything the supervisor needs to run a job (`spec.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    /// Job identifier.
    pub job_id: String,
    /// Identity to drop to; `None` keeps the current one.
    pub credentials: Option<qjob_spawn::Credentials>,
    /// Script to execute.
    pub script_path: PathBuf,
    /// Working directory.
    pub workdir: PathBuf,
    /// Environment of the job.
    pub env: BTreeMap<String, String>,
    /// CPUs to pin to.
    pub cpus: Vec<u32>,
    /// Memory limit in MB; memory is limited only when set.
    pub mem_limit_mb: Option<u32>,
    /// Wall-clock limit in seconds.
    pub walltime_sec: Option<u32>,
    /// File receiving stdout.
    pub log_stdout: PathBuf,
    /// File receiving stderr.
    pub log_stderr: PathBuf,
    /// Cgroup settings, if any.
    pub cgroup: Option<CgroupSpec>,
    /// Seconds between SIGTERM and SIGKILL.
    #[serde(default = "default_grace")]
    pub term_grace_sec: u32,
}

/// Identity of the supervisor and its job (`supervisor.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SupervisorRecord {
    /// Boot id the pids belong to.
    pub boot_id: String,
    /// Supervisor pid.
    pub pid: u32,
    /// Supervisor start time (clock ticks since boot).
    pub start_time: u64,
    /// Job pid, once started.
    #[serde(default)]
    pub job_pid: Option<u32>,
    /// Job start time (clock ticks since boot).
    #[serde(default)]
    pub job_start_time: Option<u64>,
}

/// Why a job ended abnormally.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndReason {
    /// The job could not be started, or was killed because it could not be tracked after starting.
    Spawn,
    /// The walltime limit was exceeded.
    Walltime,
    /// The supervisor was asked to terminate.
    Terminated,
}

/// How a job ended (`result.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobResult {
    /// Exit code; negative signal number if signalled; `None` if it never started.
    pub exit_code: Option<i32>,
    /// When the job started.
    pub started_at: Option<Timestamp>,
    /// When the job finished.
    pub finished_at: Timestamp,
    /// Abnormal end reason, if any.
    #[serde(default)]
    pub reason: Option<EndReason>,
    /// Number of OOM kills in the cgroup.
    #[serde(default)]
    pub oom_kills: u64,
    /// Peak memory in MB.
    #[serde(default)]
    pub peak_mem_mb: Option<u32>,
    /// The supervisor's error, if one ended the job: a start failure or a later internal error.
    #[serde(default)]
    pub message: Option<String>,
}

/// Reads `dir/file`; a missing file is `Ok(None)`.
///
/// # Errors
/// Unreadable JSON (empty, truncated or wrong shape) is `ErrorKind::InvalidData`;
/// other I/O errors are returned as they are.
pub fn read_json<T: DeserializeOwned>(dir: &Path, file: &str) -> io::Result<Option<T>> {
    match std::fs::read(dir.join(file)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Atomically replaces `dir/file` with `value` as JSON; see [`write_atomic`].
///
/// # Errors
/// Fails on serialization or I/O errors.
pub fn write_json<T: Serialize>(dir: &Path, file: &str, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    write_atomic(dir, file, &bytes)
}

/// Atomically replaces `dir/file` with `bytes` (mode 0600).
///
/// Writes a temporary file in `dir`, syncs it, renames it over the target and
/// syncs the directory (best effort).
///
/// # Errors
/// Fails on I/O errors; the temporary file is removed.
pub fn write_atomic(dir: &Path, file: &str, bytes: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(
        ".{file}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, dir.join(file))
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_round_trip_and_ignore_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let result = JobResult {
            exit_code: Some(-15),
            started_at: None,
            finished_at: Timestamp::UNIX_EPOCH,
            reason: Some(EndReason::Walltime),
            oom_kills: 0,
            peak_mem_mb: Some(12),
            message: None,
        };
        write_json(dir.path(), RESULT_FILE, &result).unwrap();
        assert_eq!(
            read_json::<JobResult>(dir.path(), RESULT_FILE).unwrap(),
            Some(result)
        );
        std::fs::write(
            dir.path().join(RESULT_FILE),
            r#"{"exit_code":0,"started_at":null,"finished_at":"1970-01-01T00:00:00Z","added_later":1}"#,
        )
        .unwrap();
        let old = read_json::<JobResult>(dir.path(), RESULT_FILE)
            .unwrap()
            .unwrap();
        assert_eq!(
            (old.exit_code, old.reason, old.oom_kills),
            (Some(0), None, 0)
        );
    }

    #[test]
    fn missing_file_is_none_and_truncated_file_is_invalid_data() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_json::<JobResult>(dir.path(), RESULT_FILE).unwrap(),
            None
        );
        for text in [r#"{"exit_code":0,"fin"#, "", r#"{"exit_code":"x"}"#] {
            std::fs::write(dir.path().join(RESULT_FILE), text).unwrap();
            let err = read_json::<JobResult>(dir.path(), RESULT_FILE).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{text:?}");
        }
    }

    #[test]
    fn write_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            SUPERVISOR_FILE,
            &SupervisorRecord {
                boot_id: "b".into(),
                pid: 1,
                start_time: 2,
                job_pid: None,
                job_start_time: None,
            },
        )
        .unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(SUPERVISOR_FILE)]);
    }

    #[test]
    fn spec_defaults_and_private_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(SPEC_FILE),
            r#"{"job_id":"j","credentials":{"uid":1,"gid":2,"groups":[3]},"script_path":"/s","workdir":"/w",
                "env":{"A":"b"},"cpus":[0],"mem_limit_mb":null,"walltime_sec":null,
                "log_stdout":"/o","log_stderr":"/e","cgroup":null}"#,
        )
        .unwrap();
        let spec = read_json::<JobSpec>(dir.path(), SPEC_FILE)
            .unwrap()
            .unwrap();
        assert_eq!(spec.term_grace_sec, 10);
        assert_eq!(spec.credentials.unwrap().groups, vec![3]);
        write_json(dir.path(), SPEC_FILE, &spec_min()).unwrap();
        let mode = std::fs::metadata(dir.path().join(SPEC_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    fn spec_min() -> JobSpec {
        JobSpec {
            job_id: "j".into(),
            credentials: None,
            script_path: "/s".into(),
            workdir: "/w".into(),
            env: BTreeMap::new(),
            cpus: vec![],
            mem_limit_mb: None,
            walltime_sec: None,
            log_stdout: "/o".into(),
            log_stderr: "/e".into(),
            cgroup: None,
            term_grace_sec: 10,
        }
    }
}
