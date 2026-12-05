//! Starting queued jobs (design §7.3), in each reservation and the shared pool.

use std::collections::HashSet;

use anyhow::Context;
use jiff::Timestamp;
use qjob_core::gpu_blocks::max_contiguous_run;
use qjob_core::job::{JobId, JobStatus};
use qjob_core::reservation::Reservation;
use qjob_core::schedule::{AGING_FACTOR, Limits, QueuedJob};
use qjob_core::scope::{
    ScopedStart, ScopesInput, Waiting, plan_scopes, reservation_limits, shared_limits,
};
use qjob_db::{
    JobRow, ReservationRow, ResourceRow, active_jobs, get_job, lock_resources, mark_running,
    queued_jobs,
};
use qjob_supervisor::cgroup::check_ready;
use tracing::{debug, error, warn};

use super::{Engine, PassError};
use crate::reservations::{core_reservations, holders_among, node_limits, settle};

/// Queued jobs already warned about as unsatisfiable, under one configuration.
#[derive(Debug, Default)]
pub(super) struct Unsatisfiable {
    /// The configuration the set belongs to.
    config: Option<Config>,
    warned: HashSet<JobId>,
}

/// What decides whether a job can fit its scope: when the resources were last changed, and the
/// ID and state of each reservation.
#[derive(Debug, PartialEq, Eq)]
struct Config {
    resources: Timestamp,
    reservations: Vec<(i64, bool)>,
}

impl Config {
    fn of(resources: &ResourceRow, rows: &[ReservationRow]) -> Self {
        Self {
            resources: resources.updated_at,
            reservations: rows.iter().map(|row| (row.id, row.active)).collect(),
        }
    }
}

impl Unsatisfiable {
    /// Records `now`, the jobs `config` cannot satisfy, and returns those not warned about yet.
    ///
    /// A new configuration forgets every warning; a job no longer in `now` is forgotten too.
    fn update<'a>(&mut self, config: Config, now: &'a [JobId]) -> Vec<&'a JobId> {
        if self.config.as_ref() != Some(&config) {
            self.config = Some(config);
            self.warned.clear();
        }
        let fresh = now.iter().filter(|id| !self.warned.contains(id)).collect();
        self.warned = now.iter().cloned().collect();
        fresh
    }
}

impl Engine {
    /// Runs one scheduling pass: settles the reservations, then starts the queued jobs that fit
    /// their scope now.
    ///
    /// The plan is made and recorded in one transaction that holds the resource row; the
    /// jobs are launched after the commit. A job its scope can never satisfy is warned about
    /// once, until the configuration or a reservation's state changes.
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
        let rows = settle(&mut tx, &resources, &active, now)
            .await
            .context("settling the reservations")?;

        let node = node_limits(&resources);
        let topology = self
            .deps
            .host_topology
            .managed(resources.total_cpus, &resources.gpu_ids);
        let reservations = core_reservations(&rows);
        let holders = holders_among(&active, &rows);
        let waiting: Vec<Waiting> = queued.iter().map(waiting).collect();
        let plan = plan_scopes(&ScopesInput {
            now,
            node: &node,
            topology: &topology,
            reservations: &reservations,
            holders: &holders,
            queued: &waiting,
            max_workers: self.deps.max_workers,
            aging_factor: AGING_FACTOR,
        });
        self.warn_unsatisfiable(&resources, &rows, &queued, &plan.unsatisfiable);
        if !plan.starts.is_empty() {
            self.check_cgroup().await.map_err(PassError::Fatal)?;
        }

        let mut started = Vec::with_capacity(plan.starts.len());
        for ScopedStart { start, reservation } in plan.starts {
            let marked = mark_running(
                &mut tx,
                &start.id,
                &start.cpus,
                &start.gpus,
                now,
                reservation,
            )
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
                    reservation_id: reservation,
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

    /// Warns about the jobs of `ids` not warned about under this configuration yet.
    fn warn_unsatisfiable(
        &mut self,
        resources: &ResourceRow,
        rows: &[ReservationRow],
        queued: &[JobRow],
        ids: &[JobId],
    ) {
        let fresh = self.unsatisfiable.update(Config::of(resources, rows), ids);
        if fresh.is_empty() {
            return;
        }
        let largest = max_contiguous_run(resources.gpu_ids.iter().copied());
        let node = node_limits(resources);
        let reservations = core_reservations(rows);
        let jobs = fresh
            .into_iter()
            .filter_map(|id| queued.iter().find(|job| job.id == *id));
        for job in jobs {
            let scope = if rows.is_empty() {
                String::new()
            } else {
                scope_note(job, &node, rows, &reservations)
            };
            warn!(
                "Skipping job {} (user={} name={}): it requests cpus={} gpus={} mem={}MB, which \
                 the current resource configuration can never satisfy (largest block of \
                 consecutive GPU IDs: {largest}). It stays queued until the configuration \
                 changes.{scope}",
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

/// A sentence naming the scope `job` does not fit, and its size.
///
/// `rows` and `reservations` are the same reservations, in the same order.
fn scope_note(
    job: &JobRow,
    node: &Limits,
    rows: &[ReservationRow],
    reservations: &[Reservation],
) -> String {
    let home = rows
        .iter()
        .zip(reservations)
        .find(|(row, _)| row.members.contains(&job.username));
    let (scope, limits) = match home {
        Some((row, reservation)) => (
            format!("reservation {}, which it does not fit", row.name),
            reservation_limits(node, reservation),
        ),
        None => (
            "the shared pool, which it does not fit as the reservations leave it now".to_owned(),
            shared_limits(node, reservations),
        ),
    };
    format!(
        " It belongs to {scope} (cpus={} largest block of consecutive GPU IDs: {} mem={}MB).",
        limits.cpu_ids.len(),
        max_contiguous_run(limits.gpu_ids.iter().copied()),
        limits.total_mem_mb,
    )
}

fn waiting(job: &JobRow) -> Waiting {
    Waiting {
        job: QueuedJob {
            id: job.id.clone(),
            cpus: job.req_cpus,
            gpus: job.req_gpus,
            mem_mb: job.req_mem_mb,
            walltime_sec: job.walltime_sec,
            priority: job.priority,
            submitted_at: job.submitted_at,
        },
        user: job.username.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: [&JobId; 0] = [];

    fn ids(names: &[&str]) -> Vec<JobId> {
        names.iter().map(|name| name.parse().unwrap()).collect()
    }

    /// Resources changed at `resources`, and reservations as (ID, active) pairs.
    fn at(resources: Timestamp, reservations: &[(i64, bool)]) -> Config {
        Config {
            resources,
            reservations: reservations.to_vec(),
        }
    }

    #[test]
    fn each_job_is_reported_once_per_configuration() {
        let config = Timestamp::UNIX_EPOCH;
        let changed = config + jiff::SignedDuration::from_secs(1);
        let both = ids(&["aaaaaaaaaaaa", "bbbbbbbbbbbb"]);
        let mut reports = Unsatisfiable::default();

        assert_eq!(reports.update(at(config, &[]), &both[..1]), [&both[0]]);
        assert_eq!(reports.update(at(config, &[]), &both), [&both[1]]);
        assert_eq!(reports.update(at(config, &[]), &both), NONE);
        assert_eq!(
            reports.update(at(changed, &[]), &both),
            [&both[0], &both[1]]
        );
        assert_eq!(reports.update(at(changed, &[]), &both), NONE);
    }

    #[test]
    fn a_job_no_longer_reported_is_forgotten() {
        let config = Timestamp::UNIX_EPOCH;
        let job = ids(&["aaaaaaaaaaaa"]);
        let mut reports = Unsatisfiable::default();

        assert_eq!(reports.update(at(config, &[]), &job), [&job[0]]);
        assert_eq!(reports.update(at(config, &[]), &[]), NONE);
        assert_eq!(reports.update(at(config, &[]), &job), [&job[0]]);
    }

    #[test]
    fn each_job_is_reported_again_when_a_reservation_comes_changes_state_or_goes() {
        let config = Timestamp::UNIX_EPOCH;
        let job = ids(&["aaaaaaaaaaaa"]);
        let mut reports = Unsatisfiable::default();

        assert_eq!(reports.update(at(config, &[]), &job), [&job[0]]);
        assert_eq!(reports.update(at(config, &[(1, false)]), &job), [&job[0]]);
        assert_eq!(reports.update(at(config, &[(1, false)]), &job), NONE);
        assert_eq!(reports.update(at(config, &[(1, true)]), &job), [&job[0]]);
        assert_eq!(
            reports.update(at(config, &[(1, true), (2, false)]), &job),
            [&job[0]]
        );
        assert_eq!(reports.update(at(config, &[(2, false)]), &job), [&job[0]]);
    }
}
