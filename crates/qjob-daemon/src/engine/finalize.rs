//! Recording how a job ended (design §7.5).

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;

use anyhow::Context;
use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_db::{Finalization, finalize_job, lock_job};
use qjob_supervisor::protocol::{EndReason, JobResult, LOG_FILE, RESULT_FILE, read_json};
use tracing::{debug, info, warn};

use super::reconcile::EMPTY_WAIT;
use super::{Engine, Watch, has_exited, reap};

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
    /// A watched supervisor that still runs is watched again instead. A `result.json` that is
    /// not valid JSON counts as none. Without a result, the processes the job left are stopped
    /// first; if they cannot be, the job stays active in the database and is left to
    /// [`Engine::reconcile`]. A job finalised elsewhere is only cleaned up.
    ///
    /// # Errors
    ///
    /// Fails when `result.json` cannot be read or the database cannot be read or written. The
    /// job directory is then kept and the job waits for [`Engine::retry_pending`].
    pub async fn collect(&mut self, id: &JobId) -> anyhow::Result<()> {
        self.collect_by(id, Instant::now() + EMPTY_WAIT).await
    }

    /// [`Engine::collect`], waiting for a lost job's cgroup to empty until `deadline` at most.
    pub(super) async fn collect_by(&mut self, id: &JobId, deadline: Instant) -> anyhow::Result<()> {
        if let Some(Watch::Running(supervisor)) = self.watched.remove(id) {
            match has_exited(&supervisor.pidfd) {
                Ok(true) => reap(id, supervisor.child).await,
                Ok(false) => {
                    warn!(job = %id, "the supervisor still runs; watching it again");
                    self.start_watcher(id, supervisor);
                    return Ok(());
                }
                Err(error) => {
                    warn!(job = %id, "cannot tell whether the supervisor runs: {error}");
                    if let Some(child) = supervisor.child {
                        self.strays.insert(id.clone(), child);
                    }
                    return Ok(());
                }
            }
        }
        self.watched.insert(id.clone(), Watch::Pending);
        let dir = self.job_dir(id);
        let result = read_result(id, &dir).await?;
        if result.is_none() && !self.stop_lost(id, &dir, deadline).await {
            warn!(
                job = %id,
                "processes of the job are still running; it keeps its resources until they end"
            );
            self.watched.remove(id);
            return Ok(());
        }
        // The lock keeps the status that `decide` sees until the outcome replaces it.
        let mut tx = self.deps.pool.begin().await.context("reading the job")?;
        match lock_job(&mut tx, id).await.context("reading the job")? {
            Some(row) if row.status.is_active() => {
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
                finalize_job(&mut *tx, id, &finalization)
                    .await
                    .context("recording the outcome")?;
                tx.commit().await.context("recording the outcome")?;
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
            }
            Some(row) => {
                info!(job = %id, status = row.status.as_str(), "job was already finalised");
            }
            None => warn!(job = %id, "job is no longer in the database"),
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

/// Reads `result.json`; a missing one, or one that is not valid JSON, is `None`.
async fn read_result(id: &JobId, dir: &Path) -> anyhow::Result<Option<JobResult>> {
    let dir = dir.to_owned();
    let read = tokio::task::spawn_blocking(move || read_json::<JobResult>(&dir, RESULT_FILE))
        .await
        .with_context(|| format!("reading {RESULT_FILE}"))?;
    match read {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            warn!(job = %id, "ignoring {RESULT_FILE}: {error}");
            Ok(None)
        }
        read => read.with_context(|| format!("reading {RESULT_FILE}")),
    }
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
