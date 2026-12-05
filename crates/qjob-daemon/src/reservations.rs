//! Reservations as the scheduler sees them, and the changes of state each pass makes
//! (design §6.2, §6.6, §7.2).

use jiff::{SignedDuration, Timestamp};
use qjob_core::job::JobStatus;
use qjob_core::reservation::{Holder, Reservation, readiness};
use qjob_core::schedule::{Limits, RunningJob};
use qjob_db::{
    DbError, JobRow, ReservationRow, ResourceRow, delete_reservation, list_reservations,
    update_reservation,
};
use sqlx::{Postgres, Transaction};
use tracing::info;

/// The node's managed resources.
pub(crate) fn node_limits(resources: &ResourceRow) -> Limits {
    Limits::node(
        resources.total_cpus,
        resources.gpu_ids.clone(),
        resources.total_mem_mb,
        resources.max_walltime_sec,
    )
}

/// The rows as the core sees them, in the same order.
pub(crate) fn core_reservations(rows: &[ReservationRow]) -> Vec<Reservation> {
    rows.iter()
        .map(|row| Reservation {
            id: row.id,
            gpus: row.gpu_ids.iter().copied().collect(),
            cpus: row.cpu_ids.iter().copied().collect(),
            mem_mb: row.mem_mb,
            members: row.members.iter().cloned().collect(),
            active: row.active,
        })
        .collect()
}

/// The running and cancelling jobs `active`, each with the reservation that started it.
pub(crate) fn holders(active: &[JobRow]) -> Vec<Holder> {
    active
        .iter()
        .map(|job| Holder {
            job: running_job(job),
            user: job.username.clone(),
            started_by: job.reservation_id,
        })
        .collect()
}

/// [`holders`] with the jobs of reservations missing from `rows` in the shared pool, as the
/// database records them once their reservation is deleted.
pub(crate) fn holders_among(active: &[JobRow], rows: &[ReservationRow]) -> Vec<Holder> {
    let mut holders = holders(active);
    for holder in &mut holders {
        if holder
            .started_by
            .is_some_and(|id| rows.iter().all(|row| row.id != id))
        {
            holder.started_by = None;
        }
    }
    holders
}

/// Deletes the reservations past their deadline and activates the pending ones that are ready;
/// returns the rows left, oldest first.
///
/// Pending rows are judged oldest first, each counting those activated before it as active. An
/// activated `--for` reservation gets its deadline. `tx` must hold the resource row lock
/// ([`qjob_db::lock_resources`]), and `active` must be the jobs holding resources under it.
///
/// # Errors
///
/// Returns an error if a query fails or a stored value is invalid.
pub(crate) async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    resources: &ResourceRow,
    active: &[JobRow],
    now: Timestamp,
) -> Result<Vec<ReservationRow>, DbError> {
    let mut rows = Vec::new();
    for row in list_reservations(&mut **tx).await? {
        match row.expires_at {
            Some(deadline) if deadline <= now => {
                delete_reservation(tx, row.id).await?;
                info!(
                    reservation = %row.name,
                    owner = %row.owner,
                    %deadline,
                    "removed the reservation: its deadline has passed"
                );
            }
            _ => rows.push(row),
        }
    }

    let holders = holders_among(active, &rows);
    let mut all = core_reservations(&rows);
    for (index, row) in rows.iter_mut().enumerate() {
        if row.active || !readiness(resources.total_mem_mb, &all, index, &holders, now).is_ready() {
            continue;
        }
        row.active = true;
        row.activated_at = Some(now);
        if let Some(duration) = row.duration_sec.take() {
            row.expires_at = Some(now + SignedDuration::from_secs(i64::from(duration)));
        }
        update_reservation(tx, row).await?;
        all[index].active = true;
        info!(
            reservation = %row.name,
            owner = %row.owner,
            "activated the reservation: no job outside it holds its IDs and its memory is free"
        );
    }
    Ok(rows)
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
