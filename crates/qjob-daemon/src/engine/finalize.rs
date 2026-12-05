//! Recording how a job ended (design §7.5).

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::Context;
use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_db::{Finalization, finalize_job, get_job};
use qjob_supervisor::protocol::{EndReason, JobResult, LOG_FILE, RESULT_FILE, read_json};
use tracing::{debug, info, warn};

use super::{Engine, Watch};

/// How much of the end of `supervisor.log` goes to the daemon's log for a lost or unstartable job.
const LOG_TAIL_BYTES: u64 = 2048;

/// The final state of a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Terminal status.
    pub status: JobStatus,
    /// Why the job failed.
    pub fail_reason: Option<FailReason>,
    /// Exit code of the script.
    pub exit_code: Option<i32>,
}

/// Decides the final state from the job's status in the database and its supervisor's result.
///
/// Cancelling wins over everything; without a result the job is lost.
#[must_use]
pub fn decide(db_status: JobStatus, result: Option<&JobResult>) -> Outcome {
    let exit_code = result.and_then(|result| result.exit_code);
    let outcome = |status, fail_reason| Outcome {
        status,
        fail_reason,
        exit_code,
    };
    if db_status == JobStatus::Cancelling {
        return outcome(JobStatus::Cancelled, None);
    }
    let Some(result) = result else {
        return outcome(JobStatus::Failed, Some(FailReason::Lost));
    };
    match result.reason {
        Some(EndReason::Spawn) => outcome(JobStatus::Failed, Some(FailReason::Spawn)),
        Some(EndReason::Walltime) => outcome(JobStatus::Failed, Some(FailReason::Walltime)),
        Some(EndReason::Terminated) => outcome(JobStatus::Failed, Some(FailReason::Terminated)),
        None if result.oom_kills > 0 && exit_code != Some(0) => {
            outcome(JobStatus::Failed, Some(FailReason::Oom))
        }
        None if exit_code == Some(0) => outcome(JobStatus::Done, None),
        None => outcome(JobStatus::Failed, None),
    }
}

impl Engine {
    /// Records the outcome of a job whose supervisor has exited, then wakes the engine.
    ///
    /// An unreadable `result.json` counts as none. A job finalised elsewhere is only cleaned up.
    ///
    /// # Errors
    ///
    /// Fails when the database cannot be read or written. The job directory is then kept and
    /// the job waits for [`Engine::retry_pending`].
    pub async fn collect(&mut self, id: &JobId) -> anyhow::Result<()> {
        self.watched.insert(id.clone(), Watch::Pending);
        let dir = self.job_dir(id);
        let result = read_result(id, &dir).await;
        let row = get_job(&self.deps.pool, id)
            .await
            .context("reading the job")?;
        if let Some(row) = row {
            let outcome = decide(row.status, result.as_ref());
            let finalization = Finalization {
                status: outcome.status,
                fail_reason: outcome.fail_reason,
                exit_code: outcome.exit_code,
                finished_at: result
                    .as_ref()
                    .map_or_else(Timestamp::now, |result| result.finished_at),
                peak_mem_mb: result.as_ref().and_then(|result| result.peak_mem_mb),
            };
            let recorded = finalize_job(&self.deps.pool, id, &finalization)
                .await
                .context("recording the outcome")?;
            if recorded {
                info!(
                    job = %id,
                    status = outcome.status.as_str(),
                    fail_reason = outcome.fail_reason.map(FailReason::as_str),
                    exit_code = outcome.exit_code,
                    "job ended"
                );
                if matches!(
                    outcome.fail_reason,
                    Some(FailReason::Lost | FailReason::Spawn)
                ) {
                    log_supervisor_tail(id, &dir).await;
                }
                if outcome.fail_reason == Some(FailReason::Lost) {
                    stop_leftovers(id);
                }
            } else {
                info!(job = %id, status = row.status.as_str(), "job was already finalised");
            }
        } else {
            warn!(job = %id, "job is no longer in the database");
        }
        match tokio::fs::remove_dir_all(&dir).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                warn!(job = %id, "cannot remove {}: {error}", dir.display());
            }
            _ => {}
        }
        self.watched.remove(id);
        self.handle.wake();
        Ok(())
    }
}

/// Stops the processes a lost job left behind.
fn stop_leftovers(_id: &JobId) {
    // Stub: Task 17 implements this as `reconcile::stop_leftovers(cgroup, job_id, record)`.
}

/// Reads `result.json`; a missing or unreadable one is `None`.
async fn read_result(id: &JobId, dir: &Path) -> Option<JobResult> {
    let dir = dir.to_owned();
    let read = tokio::task::spawn_blocking(move || read_json::<JobResult>(&dir, RESULT_FILE))
        .await
        .map_err(io::Error::other)
        .and_then(|read| read);
    read.unwrap_or_else(|error| {
        warn!(job = %id, "ignoring {RESULT_FILE}: {error}");
        None
    })
}

/// Copies the end of the supervisor's log into the daemon's log.
async fn log_supervisor_tail(id: &JobId, dir: &Path) {
    let path = dir.join(LOG_FILE);
    let tail = tokio::task::spawn_blocking(move || read_tail(&path, LOG_TAIL_BYTES))
        .await
        .map_err(io::Error::other)
        .and_then(|tail| tail);
    match tail {
        Ok(tail) if tail.trim().is_empty() => {}
        Ok(tail) => warn!(job = %id, "the supervisor log ends with:\n{}", tail.trim_end()),
        Err(error) => debug!(job = %id, "no supervisor log: {error}"),
    }
}

fn read_tail(path: &Path, max_bytes: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(max_bytes)))?;
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
