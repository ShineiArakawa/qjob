//! Starting queued jobs (design §7.3).

use std::collections::HashSet;

use anyhow::Context;
use jiff::Timestamp;
use qjob_core::gpu_blocks::max_contiguous_run;
use qjob_core::job::{JobId, JobStatus};
use qjob_core::schedule::{AGING_FACTOR, Limits, PlanInput, QueuedJob, RunningJob, plan};
use qjob_db::{
    JobRow, ResourceRow, active_jobs, get_job, lock_resources, mark_running, queued_jobs,
};
use qjob_supervisor::cgroup::check_ready;
use tracing::{debug, error, warn};

use super::{Engine, PassError};

/// Queued jobs already warned about as unsatisfiable, under one resource configuration.
#[derive(Debug, Default)]
pub(super) struct Unsatisfiable {
    /// `updated_at` of the configuration the set belongs to.
    config: Option<Timestamp>,
    warned: HashSet<JobId>,
}

impl Unsatisfiable {
    /// Records `now`, the jobs the configuration of `updated_at` cannot satisfy, and returns
    /// those not warned about yet.
    ///
    /// A new configuration forgets every warning; a job no longer in `now` is forgotten too.
    fn update<'a>(&mut self, updated_at: Timestamp, now: &'a [JobId]) -> Vec<&'a JobId> {
        if self.config != Some(updated_at) {
            self.config = Some(updated_at);
            self.warned.clear();
        }
        let fresh = now.iter().filter(|id| !self.warned.contains(id)).collect();
        self.warned = now.iter().cloned().collect();
        fresh
    }
}

impl Engine {
    /// Runs one scheduling pass: starts the queued jobs that fit now.
    ///
    /// The plan is made and recorded in one transaction that holds the resource row; the
    /// jobs are launched after the commit. A job the configuration can never satisfy is
    /// warned about once, until the configuration changes.
    ///
    /// # Errors
    ///
    /// [`PassError::Transient`] when the plan cannot be read or recorded. [`PassError::Fatal`]
    /// when the job cgroup cannot take jobs, before anything is marked, or when the host fails a
    /// launch; the jobs of the pass not launched yet then go back to the queue. A job that
    /// cannot be launched for its own reasons is logged.
    pub async fn tick(&mut self) -> Result<(), PassError> {
        let started = self.mark_planned().await?;
        debug!(started = started.len(), "scheduling pass");
        for (launched, job) in started.iter().enumerate() {
            match self.launch_started(job).await {
                Ok(()) => {}
                Err(PassError::Transient(error)) => warn!(job = %job.id, "{error:#}"),
                Err(fatal) => {
                    for job in &started[launched + 1..] {
                        self.unstart(job).await;
                    }
                    return Err(fatal);
                }
            }
        }
        Ok(())
    }

    /// Plans the pass and marks its jobs running in one transaction; returns them as marked.
    async fn mark_planned(&mut self) -> Result<Vec<JobRow>, PassError> {
        let mut tx = self.deps.pool.begin().await.context("planning")?;
        let resources = lock_resources(&mut tx)
            .await
            .context("reading the resources")?;
        let active = active_jobs(&mut *tx)
            .await
            .context("reading the active jobs")?;
        let queued = queued_jobs(&mut *tx).await.context("reading the queue")?;
        // Not earlier: a job read here may have been submitted while the pass waited.
        let now = Timestamp::now();

        let limits = Limits {
            total_cpus: resources.total_cpus,
            gpu_ids: resources.gpu_ids.clone(),
            total_mem_mb: resources.total_mem_mb,
            max_walltime_sec: resources.max_walltime_sec,
        };
        let topology = self
            .deps
            .host_topology
            .managed(limits.total_cpus, &limits.gpu_ids);
        let running: Vec<RunningJob> = active.iter().map(running_job).collect();
        let waiting: Vec<QueuedJob> = queued.iter().map(queued_job).collect();
        let plan = plan(&PlanInput {
            now,
            limits: &limits,
            topology: &topology,
            running: &running,
            queued: &waiting,
            max_workers: self.deps.max_workers,
            aging_factor: AGING_FACTOR,
        });
        self.warn_unsatisfiable(&resources, &queued, &plan.unsatisfiable);
        if !plan.starts.is_empty() {
            self.check_cgroup().await.map_err(PassError::Fatal)?;
        }

        let mut started = Vec::with_capacity(plan.starts.len());
        for start in plan.starts {
            let marked = mark_running(&mut tx, &start.id, &start.cpus, &start.gpus, now)
                .await
                .with_context(|| format!("marking job {} running", start.id))?;
            let read = queued.iter().find(|job| job.id == start.id);
            if !marked {
                debug!(job = %start.id, "the job left the queue before it could start");
            } else if let Some(job) = read {
                started.push(JobRow {
                    status: JobStatus::Running,
                    assigned_cpus: start.cpus,
                    assigned_gpus: start.gpus,
                    started_at: Some(now),
                    ..job.clone()
                });
            } else {
                // The plan only starts jobs read from the queue.
                error!(job = %start.id, "started a job the pass did not read");
            }
        }
        tx.commit().await.context("recording the started jobs")?;
        Ok(started)
    }

    /// Checks that the job cgroup, if any, can take jobs.
    async fn check_cgroup(&self) -> anyhow::Result<()> {
        let Some(root) = self.deps.cgroup.as_ref().map(|root| root.path.clone()) else {
            return Ok(());
        };
        let shown = root.display().to_string();
        tokio::task::spawn_blocking(move || check_ready(&root))
            .await?
            .with_context(|| format!("the job cgroup {shown} cannot take jobs"))
    }

    /// Launches a job this pass marked running, as recorded in `planned`.
    ///
    /// The job is read again in case it was cancelled meanwhile; if that read fails, it is
    /// launched as planned rather than left running without a supervisor.
    async fn launch_started(&mut self, planned: &JobRow) -> Result<(), PassError> {
        let id = &planned.id;
        let fresh = match get_job(&self.deps.pool, id).await {
            Ok(Some(job)) if job.status.is_active() => Some(job),
            Ok(Some(job)) => {
                debug!(job = %id, status = job.status.as_str(), "not starting an ended job");
                return Ok(());
            }
            Ok(None) => {
                warn!(job = %id, "the job vanished before it could start");
                return Ok(());
            }
            Err(error) => {
                warn!(job = %id, "cannot read the job again, starting it as planned: {error}");
                None
            }
        };
        self.launch(fresh.as_ref().unwrap_or(planned)).await
    }

    fn warn_unsatisfiable(&mut self, resources: &ResourceRow, queued: &[JobRow], ids: &[JobId]) {
        let fresh = self.unsatisfiable.update(resources.updated_at, ids);
        if fresh.is_empty() {
            return;
        }
        let largest = max_contiguous_run(resources.gpu_ids.iter().copied());
        let rows = fresh
            .into_iter()
            .filter_map(|id| queued.iter().find(|job| job.id == *id));
        for job in rows {
            warn!(
                "Skipping job {} (user={} name={}): it requests cpus={} gpus={} mem={}MB, which \
                 the current resource configuration can never satisfy (largest block of \
                 consecutive GPU IDs: {largest}). It stays queued until the configuration \
                 changes.",
                job.id,
                job.username,
                job.name.as_deref().unwrap_or("None"),
                job.req_cpus,
                job.req_gpus,
                job.req_mem_mb,
            );
        }
    }
}

fn running_job(job: &JobRow) -> RunningJob {
    RunningJob {
        id: job.id.clone(),
        cpus: job.assigned_cpus.clone(),
        gpus: job.assigned_gpus.clone(),
        mem_mb: job.req_mem_mb,
        walltime_sec: job.walltime_sec,
        started_at: job.started_at,
        cancelling: job.status == JobStatus::Cancelling,
    }
}

fn queued_job(job: &JobRow) -> QueuedJob {
    QueuedJob {
        id: job.id.clone(),
        cpus: job.req_cpus,
        gpus: job.req_gpus,
        mem_mb: job.req_mem_mb,
        walltime_sec: job.walltime_sec,
        priority: job.priority,
        submitted_at: job.submitted_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [&JobId; 0] = [];

    fn ids(names: &[&str]) -> Vec<JobId> {
        names.iter().map(|name| name.parse().unwrap()).collect()
    }

    #[test]
    fn each_job_is_reported_once_per_configuration() {
        let config = Timestamp::UNIX_EPOCH;
        let changed = config + jiff::SignedDuration::from_secs(1);
        let both = ids(&["aaaaaaaaaaaa", "bbbbbbbbbbbb"]);
        let mut reports = Unsatisfiable::default();

        assert_eq!(reports.update(config, &both[..1]), [&both[0]]);
        assert_eq!(reports.update(config, &both), [&both[1]]);
        assert_eq!(reports.update(config, &both), NONE);
        assert_eq!(reports.update(changed, &both), [&both[0], &both[1]]);
        assert_eq!(reports.update(changed, &both), NONE);
    }

    #[test]
    fn a_job_no_longer_reported_is_forgotten() {
        let config = Timestamp::UNIX_EPOCH;
        let job = ids(&["aaaaaaaaaaaa"]);
        let mut reports = Unsatisfiable::default();

        assert_eq!(reports.update(config, &job), [&job[0]]);
        assert_eq!(reports.update(config, &[]), NONE);
        assert_eq!(reports.update(config, &job), [&job[0]]);
    }
}
