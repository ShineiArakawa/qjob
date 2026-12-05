//! Reading the tail of a job log, and the job's API representation.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use qjob_api::job::JobResponse;
use qjob_db::JobRow;

/// Why a log could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The log is missing, a symbolic link, or not a regular file.
    #[error("Log file not found: {0}")]
    NotFound(String),
    /// The log belongs to someone other than the job's user.
    #[error("{0}")]
    Forbidden(String),
    /// Opening or reading failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Opens `path` for reading without following a link in its last component.
///
/// `O_NONBLOCK` keeps the open of a FIFO from waiting for a writer; it has no effect on
/// regular files, which are the only files accepted afterwards.
fn open_log(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY)
        .open(path)
}

/// Reads the last `max_bytes` of a log without following a symbolic link.
///
/// The log must be a regular file owned by `owner_uid` (any owner when `None`). Type, owner
/// and size come from the opened descriptor, so the path cannot be swapped between the checks
/// and the read. When the start is cut off, `[log truncated: showing last N of SIZE bytes]` and
/// a newline precede the text. Bytes that are not UTF-8 become U+FFFD.
///
/// # Errors
///
/// [`LogError::NotFound`] when the path is missing, a symbolic link or not a regular file,
/// [`LogError::Forbidden`] when the owner differs, [`LogError::Io`] for any other failure.
pub fn read_tail(path: &Path, owner_uid: Option<u32>, max_bytes: u64) -> Result<String, LogError> {
    let not_found = || LogError::NotFound(path.display().to_string());
    let mut file = match open_log(path) {
        Ok(file) => file,
        Err(e) if matches!(e.raw_os_error(), Some(nix::libc::ELOOP | nix::libc::ENOENT)) => {
            return Err(not_found());
        }
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(not_found());
    }
    if owner_uid.is_some_and(|uid| meta.uid() != uid) {
        return Err(LogError::Forbidden(
            "The log file is not owned by the job's user.".to_owned(),
        ));
    }
    let size = meta.len();
    let offset = size.saturating_sub(max_bytes);
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))?;
    }
    let mut data = Vec::new();
    file.take(max_bytes).read_to_end(&mut data)?;
    let text = String::from_utf8_lossy(&data);
    if offset > 0 {
        Ok(format!(
            "[log truncated: showing last {} of {size} bytes]\n{text}",
            data.len()
        ))
    } else {
        Ok(text.into_owned())
    }
}

/// The API representation of a job row.
#[must_use]
pub fn job_response(row: &JobRow) -> JobResponse {
    JobResponse {
        id: row.id.to_string(),
        user: row.username.clone(),
        name: row.name.clone(),
        status: row.status,
        req_cpus: row.req_cpus,
        req_gpus: row.req_gpus,
        req_mem_mb: row.req_mem_mb,
        priority: row.priority,
        submitted_at: Some(row.submitted_at),
        started_at: row.started_at,
        finished_at: row.finished_at,
        exit_code: row.exit_code,
        log_stdout: row.log_stdout.clone(),
        log_stderr: row.log_stderr.clone(),
        workdir: row.workdir.clone(),
        walltime_sec: row.walltime_sec,
        assigned_cpus: row.assigned_cpus.clone(),
        assigned_gpus: row.assigned_gpus.clone(),
        fail_reason: row.fail_reason,
        peak_mem_mb: row.peak_mem_mb,
    }
}
