//! Reservations: how the scheduler sees them, the changes of state each pass makes, and the
//! requests that list, create, change and release them (design §6, §7.2, §9).

use std::collections::BTreeSet;

use anyhow::Context as _;
use jiff::{RoundMode, SignedDuration, Timestamp, TimestampRound, Unit};
use qjob_api::reservation::{
    BlockerResponse, ReservationCreateRequest, ReservationListResponse, ReservationResponse,
    ReservationStatus, ReservationUpdateRequest,
};
use qjob_core::gpu_blocks::max_contiguous_run;
use qjob_core::job::JobStatus;
use qjob_core::reservation::{
    Holder, ReadyBy, Reservation, ReservationMode, Taken, choose_block, choose_cpus, default_cpus,
    default_mem_mb, readiness,
};
use qjob_core::schedule::{Limits, QueuedJob, RunningJob};
use qjob_core::topology::Topology;
use qjob_core::units::py_repr;
use qjob_db::{
    DbError, JobRow, NewReservation, ReservationRow, ResourceRow, active_jobs, delete_reservation,
    get_resources, insert_reservation, list_reservations, lock_resources, update_reservation,
};
use sqlx::{PgExecutor, PgPool, Postgres, Transaction};
use tracing::info;

use crate::auth::CurrentUser;
use crate::jobenv::find_user;
use crate::routes::support::count;
use crate::state::AppState;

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

/// The reservations in force at `now`, oldest first.
///
/// Those past their deadline count as removed, as the next scheduling pass removes them; every
/// view of the reservations read without the resource row lock sees them this way.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is invalid.
pub(crate) async fn in_force<'e>(
    ex: impl PgExecutor<'e>,
    now: Timestamp,
) -> Result<Vec<ReservationRow>, DbError> {
    let mut rows = list_reservations(ex).await?;
    rows.retain(|row| row.expires_at.is_none_or(|deadline| deadline > now));
    Ok(rows)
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
            row.expires_at = Some(now + seconds(duration));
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

/// A queued job as the scheduler sees it.
pub(crate) fn queued_job(job: &JobRow) -> QueuedJob {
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

/// `row`, which is `all[index]`, as the API shows it.
///
/// `all` are the reservations, oldest first, and `active` the running and cancelling jobs. The
/// used IDs are those any job holds; the used memory is that of the jobs it started. A pending
/// reservation also shows what it waits for (design §6.5).
pub(crate) fn reservation_response(
    row: &ReservationRow,
    index: usize,
    all: &[ReservationRow],
    resources: &ResourceRow,
    active: &[JobRow],
    now: Timestamp,
) -> ReservationResponse {
    let in_use = |ids: fn(&JobRow) -> &Vec<u32>| -> BTreeSet<u32> {
        active.iter().flat_map(ids).copied().collect()
    };
    let gpus_in_use = in_use(|job| &job.assigned_gpus);
    let cpus_in_use = in_use(|job| &job.assigned_cpus);
    let used = |ids: &[u32], in_use: &BTreeSet<u32>| {
        count(ids.iter().filter(|id| in_use.contains(id)).count())
    };
    let (blockers, mem_shortfall_mb, ready_by) = if row.active {
        (Vec::new(), 0, None)
    } else {
        let holders = holders_among(active, all);
        let waiting = readiness(
            resources.total_mem_mb,
            &core_reservations(all),
            index,
            &holders,
            now,
        );
        let blockers = waiting
            .blockers
            .into_iter()
            .map(|blocker| BlockerResponse {
                job_id: blocker.job.to_string(),
                user: blocker.user,
                gpus: blocker.gpus,
                cpus: blocker.cpus,
                ends_by: blocker.ends_by,
            })
            .collect();
        let ready_by = match waiting.ready_by {
            ReadyBy::Now => Some(now),
            ReadyBy::At(time) => Some(time),
            ReadyBy::Unknown => None,
        };
        (blockers, waiting.mem_shortfall_mb, ready_by)
    };
    ReservationResponse {
        name: row.name.clone(),
        owner: row.owner.clone(),
        members: row.members.clone(),
        gpu_ids: row.gpu_ids.clone(),
        cpu_ids: row.cpu_ids.clone(),
        mem_mb: row.mem_mb,
        status: if row.active {
            ReservationStatus::Active
        } else {
            ReservationStatus::Pending
        },
        created_at: row.created_at,
        activated_at: row.activated_at,
        expires_at: row.expires_at,
        duration_sec: row.duration_sec,
        used_gpus: used(&row.gpu_ids, &gpus_in_use),
        used_cpus: used(&row.cpu_ids, &cpus_in_use),
        used_mem_mb: started_mem_mb(active, row.id),
        free_gpu_ids: row
            .gpu_ids
            .iter()
            .copied()
            .filter(|gpu| !gpus_in_use.contains(gpu))
            .collect(),
        blockers,
        mem_shortfall_mb,
        ready_by,
    }
}

/// Memory of the jobs in `active` that reservation `id` started.
fn started_mem_mb(active: &[JobRow], id: i64) -> u32 {
    let sum: u64 = active
        .iter()
        .filter(|job| job.reservation_id == Some(id))
        .map(|job| u64::from(job.req_mem_mb))
        .sum();
    u32::try_from(sum).unwrap_or(u32::MAX)
}

fn seconds(sec: u32) -> SignedDuration {
    SignedDuration::from_secs(i64::from(sec))
}

/// Why a request on reservations is refused.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refusal {
    /// The caller may not do it.
    #[error("{0}")]
    Forbidden(String),
    /// No reservation has the name.
    #[error("{0}")]
    NotFound(String),
    /// It clashes with another reservation or with the jobs it holds.
    #[error("{0}")]
    Conflict(String),
    /// A value is invalid or beyond a limit.
    #[error("{0}")]
    Invalid(String),
    /// A user has no OS account.
    #[error("{0}")]
    NoAccount(String),
    /// Anything else; logged, never shown.
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<DbError> for Refusal {
    fn from(err: DbError) -> Self {
        Self::Internal(err.into())
    }
}

impl From<sqlx::Error> for Refusal {
    fn from(err: sqlx::Error) -> Self {
        Self::Internal(err.into())
    }
}

/// Every reservation before its deadline, with the settings of design §6.8.
pub(crate) async fn list(pool: &PgPool) -> Result<ReservationListResponse, Refusal> {
    let seen = Snapshot::read(pool).await?;
    Ok(ReservationListResponse {
        reservations: (0..seen.rows.len())
            .map(|index| seen.response(index))
            .collect(),
        mode: seen.resources.reservation_mode.into(),
        max_gpus: seen.resources.reservation_max_gpus,
        max_sec: seen.resources.reservation_max_sec,
    })
}

/// Reservation `name`.
pub(crate) async fn show(pool: &PgPool, name: &str) -> Result<ReservationResponse, Refusal> {
    let seen = Snapshot::read(pool).await?;
    Ok(seen.response(position(&seen.rows, name)?))
}

/// Creates a reservation by design §6.3–§6.8 and returns it as settled.
///
/// The members' OS accounts are looked up before the resource row lock is taken, which a slow
/// directory would otherwise hold; a caller who may not create it is refused before that.
pub(crate) async fn create(
    state: &AppState,
    user: &CurrentUser,
    request: ReservationCreateRequest,
) -> Result<ReservationResponse, Refusal> {
    let owner = request.owner.unwrap_or_else(|| user.name.clone());
    let mode = get_resources(&state.pool).await?.reservation_mode;
    authorize_create(mode, user, &owner)?;
    let mut members: BTreeSet<String> = request.members.into_iter().collect();
    members.insert(owner.clone());
    require_accounts(members.iter().cloned().collect()).await?;

    let mut locked = Locked::take(state).await?;
    let (resources, rows, topology) = (&locked.resources, &locked.rows, &locked.topology);
    authorize_create(resources.reservation_mode, user, &owner)?;
    let end = End::asked(request.until, request.for_sec, request.forever).ok_or_else(|| {
        Refusal::Invalid("Exactly one of until, for_sec and forever must be set.".into())
    })?;
    end.check(resources, user, locked.now)?;
    let gpu_count = request
        .gpu_ids
        .as_ref()
        .map_or(request.gpus.unwrap_or_default() as usize, Vec::len);
    check_gpu_count(gpu_count, resources, user)?;
    if let Some(cpus) = request.cpus {
        check_cpu_count(cpus, resources)?;
    }

    let name = request.name.unwrap_or_else(|| owner.clone());
    if let Some(row) = rows.iter().find(|row| row.name == name) {
        return Err(Refusal::Conflict(format!(
            "A reservation named {} already exists ({}).",
            py_repr(&name),
            terms(row)
        )));
    }
    check_not_members(&members, rows)?;

    let (gpu_ids, cpu_ids) = if let Some(ids) = request.gpu_ids {
        let gpus = claim_gpus(ids, resources, rows)?;
        let cpus = request
            .cpus
            .unwrap_or_else(|| default_cpus(topology, &gpus));
        let cpus = claim_cpus(topology, &gpus, cpus, rows)?;
        (gpus, cpus)
    } else {
        locked.pick_block(request.gpus.unwrap_or_default(), request.cpus, &members)?
    };
    check_cpu_share(user, topology, &gpu_ids, count(cpu_ids.len()))?;
    let mem_mb = request
        .mem_mb
        .unwrap_or_else(|| memory_share(resources, gpu_ids.len()));
    check_mem_share(user, resources, &gpu_ids, mem_mb)?;
    check_memory_left(mem_mb, resources, rows)?;

    let (expires_at, duration_sec) = match end {
        End::At(time) => (Some(time), None),
        End::After(sec) => (None, Some(sec)),
        End::Never => (None, None),
    };
    let new = NewReservation {
        name,
        owner,
        members: members.into_iter().collect(),
        gpu_ids,
        cpu_ids,
        mem_mb,
        active: false,
        duration_sec,
        expires_at,
    };
    let id = insert_reservation(&mut locked.tx, &new, locked.now)
        .await?
        .id;
    let response = locked.commit(id).await?;
    state.engine.wake();
    info!(
        reservation = %response.name,
        user = %user.name,
        status = status_name(response.status),
        "created the reservation"
    );
    Ok(response)
}

/// Changes reservation `name` by design §6.9 and returns it as settled.
///
/// A change of its GPUs, CPUs or memory sends an active reservation back to `pending` when a
/// job outside it holds one of its IDs or its memory is short. The added members' OS accounts
/// are looked up as [`create`] looks them up.
pub(crate) async fn change(
    state: &AppState,
    user: &CurrentUser,
    name: &str,
    request: ReservationUpdateRequest,
) -> Result<ReservationResponse, Refusal> {
    let seen = Snapshot::read(&state.pool).await?;
    let row = &seen.rows[position(&seen.rows, name)?];
    authorize_change(seen.resources.reservation_mode, user, row, &request)?;
    require_accounts(request.add_members.clone()).await?;

    let mut locked = Locked::take(state).await?;
    let index = position(&locked.rows, name)?;
    let current = locked.rows[index].clone();
    authorize_change(locked.resources.reservation_mode, user, &current, &request)?;
    let others: Vec<ReservationRow> = locked
        .rows
        .iter()
        .filter(|row| row.id != current.id)
        .cloned()
        .collect();

    let mut next = current.clone();
    if let Some(end) = End::asked(request.until, request.for_sec, request.forever) {
        end.check(&locked.resources, user, locked.now)?;
        end.apply(&mut next, locked.now);
    }
    next.members = members_after(&current, &request, &others)?;
    locked.resize(&mut next, &request, user, &others)?;
    let resized = (&next.gpu_ids, &next.cpu_ids, next.mem_mb)
        != (&current.gpu_ids, &current.cpu_ids, current.mem_mb);
    // A pending one that is ready now is activated by the settling that follows.
    if resized && next.active && !locked.ready(index, &next) {
        next.active = false;
        next.activated_at = None;
    }
    update_reservation(&mut locked.tx, &next).await?;
    let response = locked.commit(next.id).await?;
    state.engine.wake();
    info!(
        reservation = %response.name,
        user = %user.name,
        status = status_name(response.status),
        "changed the reservation"
    );
    Ok(response)
}

/// Releases reservation `name`; the jobs it started keep running, counted in the shared pool.
pub(crate) async fn release(
    state: &AppState,
    user: &CurrentUser,
    name: &str,
) -> Result<(), Refusal> {
    let mut locked = Locked::take(state).await?;
    let row = &locked.rows[position(&locked.rows, name)?];
    let mode = locked.resources.reservation_mode;
    if !may_manage(mode, user, &row.owner) {
        return Err(forbidden(mode, "release", row));
    }
    delete_reservation(&mut locked.tx, row.id).await?;
    let name = row.name.clone();
    locked.tx.commit().await?;
    state.engine.wake();
    info!(reservation = %name, user = %user.name, "released the reservation");
    Ok(())
}

/// The reservations and what they hold, read in one snapshot.
struct Snapshot {
    resources: ResourceRow,
    /// The reservations before their deadline, oldest first.
    rows: Vec<ReservationRow>,
    /// The running and cancelling jobs.
    active: Vec<JobRow>,
    now: Timestamp,
}

impl Snapshot {
    /// Reads the snapshot, with the reservations [`in_force`] now.
    async fn read(pool: &PgPool) -> Result<Self, Refusal> {
        let now = Timestamp::now();
        let mut tx = pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let resources = get_resources(&mut *tx).await?;
        let rows = in_force(&mut *tx, now).await?;
        let active = active_jobs(&mut *tx).await?;
        tx.commit().await?;
        Ok(Self {
            resources,
            rows,
            active,
            now,
        })
    }

    fn response(&self, index: usize) -> ReservationResponse {
        reservation_response(
            &self.rows[index],
            index,
            &self.rows,
            &self.resources,
            &self.active,
            self.now,
        )
    }
}

/// What a change is judged against, read under the resource row lock after [`settle`].
struct Locked {
    /// The transaction that holds the lock.
    tx: Transaction<'static, Postgres>,
    resources: ResourceRow,
    /// The running and cancelling jobs.
    active: Vec<JobRow>,
    /// The reservations, oldest first.
    rows: Vec<ReservationRow>,
    /// The managed part of the host.
    topology: Topology,
    now: Timestamp,
}

impl Locked {
    /// Takes the resource row lock and settles the reservations.
    async fn take(state: &AppState) -> Result<Self, Refusal> {
        let mut tx = state.pool.begin().await?;
        let resources = lock_resources(&mut tx).await?;
        let active = active_jobs(&mut *tx).await?;
        // To the microsecond the database keeps, so that the response matches what it stores.
        let now = Timestamp::now();
        let now = now
            .round(
                TimestampRound::new()
                    .smallest(Unit::Microsecond)
                    .mode(RoundMode::Trunc),
            )
            .unwrap_or(now);
        let rows = settle(&mut tx, &resources, &active, now).await?;
        let topology = state
            .host
            .topology
            .managed(resources.total_cpus, &resources.gpu_ids);
        Ok(Self {
            tx,
            resources,
            active,
            rows,
            topology,
            now,
        })
    }

    /// Settles the reservations again, commits, and returns reservation `id` as the API shows it.
    async fn commit(mut self, id: i64) -> Result<ReservationResponse, Refusal> {
        let rows = settle(&mut self.tx, &self.resources, &self.active, self.now).await?;
        let index = rows
            .iter()
            .position(|row| row.id == id)
            .context("the reservation vanished while it was settled")?;
        let response = reservation_response(
            &rows[index],
            index,
            &rows,
            &self.resources,
            &self.active,
            self.now,
        );
        self.tx.commit().await?;
        Ok(response)
    }

    /// Picks `count` consecutive GPUs and their CPUs for a new reservation of `members` (§6.3).
    fn pick_block(
        &self,
        count: u32,
        cpus: Option<u32>,
        members: &BTreeSet<String>,
    ) -> Result<(Vec<u32>, Vec<u32>), Refusal> {
        let largest = max_contiguous_run(self.resources.gpu_ids.iter().copied());
        if count as usize > largest {
            return Err(Refusal::Invalid(format!(
                "Requested GPU count {count} exceeds the largest block of consecutive managed \
                 GPU IDs ({largest})."
            )));
        }
        // The members' jobs do not block the reservation, which `choose_block` cannot tell.
        let holders: Vec<Holder> = holders_among(&self.active, &self.rows)
            .into_iter()
            .filter(|holder| !members.contains(&holder.user))
            .collect();
        let reservations = core_reservations(&self.rows);
        let block = choose_block(
            &self.topology,
            count,
            cpus,
            &reservations,
            &holders,
            self.now,
        )
        .ok_or_else(|| {
            let held: Vec<String> = self
                .rows
                .iter()
                .map(|row| format!("{} on GPU IDs {:?}", describe(row), row.gpu_ids))
                .collect();
            Refusal::Conflict(format!(
                "No {count} consecutive GPUs with enough CPUs are left outside the \
                 reservations: {}.",
                held.join("; ")
            ))
        })?;
        Ok((block.gpus, block.cpus))
    }

    /// Gives `next` the GPUs, CPU count and memory `request` asks for (design §6.9).
    ///
    /// Without new GPUs, what the request leaves out stays; with them, it becomes their share.
    /// The CPU IDs are chosen again when the GPUs or the count change.
    fn resize(
        &self,
        next: &mut ReservationRow,
        request: &ReservationUpdateRequest,
        user: &CurrentUser,
        others: &[ReservationRow],
    ) -> Result<(), Refusal> {
        let gpus = match &request.gpu_ids {
            Some(ids) => {
                let mut ids = ids.clone();
                ids.sort_unstable();
                ids
            }
            None => next.gpu_ids.clone(),
        };
        let new_gpus = gpus != next.gpu_ids;
        if new_gpus {
            check_gpu_count(gpus.len(), &self.resources, user)?;
            claim_gpus(gpus.clone(), &self.resources, others)?;
        }
        let cpus = request.cpus.unwrap_or_else(|| {
            if new_gpus {
                default_cpus(&self.topology, &gpus)
            } else {
                count(next.cpu_ids.len())
            }
        });
        if new_gpus || cpus as usize != next.cpu_ids.len() {
            check_cpu_count(cpus, &self.resources)?;
            check_cpu_share(user, &self.topology, &gpus, cpus)?;
            next.cpu_ids = claim_cpus(&self.topology, &gpus, cpus, others)?;
        }
        let mem_mb = request.mem_mb.unwrap_or_else(|| {
            if new_gpus {
                memory_share(&self.resources, gpus.len())
            } else {
                next.mem_mb
            }
        });
        if new_gpus || mem_mb != next.mem_mb {
            check_mem_share(user, &self.resources, &gpus, mem_mb)?;
        }
        if mem_mb != next.mem_mb {
            check_memory_left(mem_mb, &self.resources, others)?;
            let jobs_mb = started_mem_mb(&self.active, next.id);
            if mem_mb < jobs_mb {
                return Err(Refusal::Conflict(format!(
                    "Reservation {} cannot hold less memory than its running jobs use: \
                     {jobs_mb} MB.",
                    py_repr(&next.name)
                )));
            }
            next.mem_mb = mem_mb;
        }
        next.gpu_ids = gpus;
        Ok(())
    }

    /// Whether `next`, in place of the reservation at `index`, can be active now (design §6.2).
    fn ready(&self, index: usize, next: &ReservationRow) -> bool {
        let mut all = self.rows.clone();
        all[index] = next.clone();
        readiness(
            self.resources.total_mem_mb,
            &core_reservations(&all),
            index,
            &holders_among(&self.active, &all),
            self.now,
        )
        .is_ready()
    }
}

/// When a reservation ends, as a request asks.
#[derive(Clone, Copy, Debug)]
enum End {
    /// At this time.
    At(Timestamp),
    /// This many seconds after it becomes active.
    After(u32),
    /// Never.
    Never,
}

impl End {
    /// The end `until`, `for_sec` or `forever` asks for, if one does.
    fn asked(until: Option<Timestamp>, for_sec: Option<u32>, forever: bool) -> Option<Self> {
        match (until, for_sec, forever) {
            (Some(time), ..) => Some(Self::At(time)),
            (None, Some(sec), _) => Some(Self::After(sec)),
            (None, None, true) => Some(Self::Never),
            (None, None, false) => None,
        }
    }

    /// Refuses an end in the past, and one beyond what the caller may ask for (design §6.8).
    fn check(
        self,
        resources: &ResourceRow,
        user: &CurrentUser,
        now: Timestamp,
    ) -> Result<(), Refusal> {
        let bound = if user.admin {
            None
        } else {
            resources.reservation_max_sec
        };
        match (self, bound) {
            (Self::Never, _) if !user.admin => Err(Refusal::Forbidden(
                "Only administrators may make a reservation without end.".into(),
            )),
            (Self::At(end), _) if end <= now => Err(Refusal::Invalid(format!(
                "The end {} is not in the future.",
                shown(end)
            ))),
            (Self::At(end), Some(max)) if end > now + seconds(max) => {
                Err(Refusal::Invalid(format!(
                    "The end {} is beyond the limit of {max} s per reservation: it must be at \
                     or before {}.",
                    shown(end),
                    shown(now + seconds(max))
                )))
            }
            (Self::After(sec), Some(max)) if sec > max => Err(Refusal::Invalid(format!(
                "Requested duration {sec} s exceeds the limit of {max} s per reservation."
            ))),
            _ => Ok(()),
        }
    }

    /// Gives `row` this end; one counted from activation starts now if `row` is active.
    fn apply(self, row: &mut ReservationRow, now: Timestamp) {
        (row.expires_at, row.duration_sec) = match self {
            Self::At(time) => (Some(time), None),
            Self::After(sec) if row.active => (Some(now + seconds(sec)), None),
            Self::After(sec) => (None, Some(sec)),
            Self::Never => (None, None),
        };
    }
}

/// Whether `user` may change or release a reservation of `owner` (design §6.8).
fn may_manage(mode: ReservationMode, user: &CurrentUser, owner: &str) -> bool {
    user.admin || (mode == ReservationMode::SelfService && user.name == owner)
}

/// Refuses `user` a reservation of `owner`: only administrators create in `admin` mode or for
/// another user (design §6.8).
fn authorize_create(mode: ReservationMode, user: &CurrentUser, owner: &str) -> Result<(), Refusal> {
    if user.admin {
        Ok(())
    } else if mode == ReservationMode::Admin {
        Err(admin_mode("create"))
    } else if owner != user.name {
        Err(Refusal::Forbidden(
            "Only administrators may create a reservation for another user.".into(),
        ))
    } else {
        Ok(())
    }
}

/// Refuses a change `user` may not make: in `self` mode a member may take only themselves out.
fn authorize_change(
    mode: ReservationMode,
    user: &CurrentUser,
    row: &ReservationRow,
    request: &ReservationUpdateRequest,
) -> Result<(), Refusal> {
    let leaves = request.remove_members == [user.name.as_str()]
        && ReservationUpdateRequest {
            remove_members: Vec::new(),
            ..request.clone()
        } == ReservationUpdateRequest::default();
    let may_leave = mode == ReservationMode::SelfService && row.members.contains(&user.name);
    if may_manage(mode, user, &row.owner) || (leaves && may_leave) {
        Ok(())
    } else {
        Err(forbidden(mode, "change", row))
    }
}

fn forbidden(mode: ReservationMode, verb: &str, row: &ReservationRow) -> Refusal {
    match mode {
        ReservationMode::Admin => admin_mode(verb),
        ReservationMode::SelfService => Refusal::Forbidden(format!(
            "Only the owner {} or an administrator may {verb} reservation {}.",
            py_repr(&row.owner),
            py_repr(&row.name)
        )),
    }
}

fn admin_mode(verb: &str) -> Refusal {
    Refusal::Forbidden(format!(
        "Only administrators may {verb} reservations: the reservation mode is 'admin'."
    ))
}

/// The members of `row` once `request` has added and removed users, whose OS accounts the caller
/// has looked up.
fn members_after(
    row: &ReservationRow,
    request: &ReservationUpdateRequest,
    others: &[ReservationRow],
) -> Result<Vec<String>, Refusal> {
    let mut members: BTreeSet<String> = row.members.iter().cloned().collect();
    let removed: BTreeSet<&String> = request.remove_members.iter().collect();
    for name in removed {
        if request.add_members.contains(name) {
            return Err(Refusal::Invalid(format!(
                "User {} cannot be both added and removed.",
                py_repr(name)
            )));
        }
        if *name == row.owner {
            return Err(Refusal::Conflict(format!(
                "The owner {} cannot be removed from reservation {}.",
                py_repr(name),
                py_repr(&row.name)
            )));
        }
        if !members.remove(name) {
            return Err(Refusal::Invalid(format!(
                "User {} is not a member of reservation {}.",
                py_repr(name),
                py_repr(&row.name)
            )));
        }
    }
    let added: BTreeSet<String> = request
        .add_members
        .iter()
        .filter(|name| !members.contains(*name))
        .cloned()
        .collect();
    check_not_members(&added, others)?;
    members.extend(added);
    Ok(members.into_iter().collect())
}

/// Refuses users without an OS account, as `POST /auth/token` does.
async fn require_accounts(names: Vec<String>) -> Result<(), Refusal> {
    tokio::task::spawn_blocking(move || {
        for name in names {
            let found = find_user(&name).context("looking up an OS account")?;
            if found.is_none() {
                return Err(Refusal::NoAccount(format!(
                    "OS user {} does not exist.",
                    py_repr(&name)
                )));
            }
        }
        Ok(())
    })
    .await
    .context("looking up OS accounts")?
}

/// Refuses users who belong to one of `others` (design §6.8).
fn check_not_members(names: &BTreeSet<String>, others: &[ReservationRow]) -> Result<(), Refusal> {
    for name in names {
        if let Some(row) = others.iter().find(|row| row.members.contains(name)) {
            return Err(Refusal::Conflict(format!(
                "User {} is already a member of {}.",
                py_repr(name),
                describe(row)
            )));
        }
    }
    Ok(())
}

/// `ids`, ascending, once they are managed GPUs that none of `others` holds.
fn claim_gpus(
    mut ids: Vec<u32>,
    resources: &ResourceRow,
    others: &[ReservationRow],
) -> Result<Vec<u32>, Refusal> {
    ids.sort_unstable();
    let unmanaged: Vec<u32> = ids
        .iter()
        .copied()
        .filter(|gpu| !resources.gpu_ids.contains(gpu))
        .collect();
    if !unmanaged.is_empty() {
        let mut managed = resources.gpu_ids.clone();
        managed.sort_unstable();
        return Err(Refusal::Invalid(format!(
            "GPU IDs {unmanaged:?} are not managed by qjob; the managed GPU IDs are {managed:?}."
        )));
    }
    let overlaps: Vec<String> = others
        .iter()
        .filter_map(|row| {
            let shared: Vec<u32> = ids
                .iter()
                .copied()
                .filter(|gpu| row.gpu_ids.contains(gpu))
                .collect();
            (!shared.is_empty())
                .then(|| format!("GPU IDs {shared:?} are held by {}", describe(row)))
        })
        .collect();
    if !overlaps.is_empty() {
        return Err(Refusal::Conflict(format!("{}.", overlaps.join("; "))));
    }
    Ok(ids)
}

/// `count` CPUs for `gpus` that none of `others` holds, by design §6.3.
fn claim_cpus(
    topology: &Topology,
    gpus: &[u32],
    count: u32,
    others: &[ReservationRow],
) -> Result<Vec<u32>, Refusal> {
    let cpus: BTreeSet<u32> = others
        .iter()
        .flat_map(|row| row.cpu_ids.iter().copied())
        .collect();
    let held_gpus: BTreeSet<u32> = others
        .iter()
        .flat_map(|row| row.gpu_ids.iter().copied())
        .collect();
    let taken = Taken {
        cpus: &cpus,
        gpus: &held_gpus,
    };
    choose_cpus(topology, gpus, count, taken).ok_or_else(|| {
        let free = count_free(topology, &cpus);
        let held: Vec<String> = others
            .iter()
            .map(|row| format!("{} with {} CPUs", describe(row), row.cpu_ids.len()))
            .collect();
        Refusal::Conflict(format!(
            "Only {free} CPUs are left outside the reservations, {count} were asked for: {}.",
            held.join("; ")
        ))
    })
}

fn count_free(topology: &Topology, taken: &BTreeSet<u32>) -> u32 {
    count(
        topology
            .nodes
            .iter()
            .flat_map(|node| node.cores.iter().flatten())
            .filter(|cpu| !taken.contains(cpu))
            .count(),
    )
}

/// Refuses more GPUs than the limit per reservation, which binds only users (design §6.8).
fn check_gpu_count(
    gpus: usize,
    resources: &ResourceRow,
    user: &CurrentUser,
) -> Result<(), Refusal> {
    match resources.reservation_max_gpus {
        Some(max) if !user.admin && gpus > max as usize => Err(Refusal::Invalid(format!(
            "Requested GPU count {gpus} exceeds the limit of {max} per reservation."
        ))),
        _ => Ok(()),
    }
}

fn check_cpu_count(cpus: u32, resources: &ResourceRow) -> Result<(), Refusal> {
    if cpus > resources.total_cpus {
        return Err(Refusal::Invalid(format!(
            "Requested CPU count {cpus} exceeds the {} managed CPUs.",
            resources.total_cpus
        )));
    }
    Ok(())
}

/// Refuses a user more CPUs than the partitions of their GPUs (design §6.8).
fn check_cpu_share(
    user: &CurrentUser,
    topology: &Topology,
    gpus: &[u32],
    cpus: u32,
) -> Result<(), Refusal> {
    let share = default_cpus(topology, gpus);
    if !user.admin && cpus > share {
        return Err(Refusal::Invalid(format!(
            "Requested CPU count {cpus} exceeds {share}, the share of GPU IDs {gpus:?}; only \
             administrators may ask for more."
        )));
    }
    Ok(())
}

/// Refuses a user more memory than their GPUs' share of it (design §6.8).
fn check_mem_share(
    user: &CurrentUser,
    resources: &ResourceRow,
    gpus: &[u32],
    mem_mb: u32,
) -> Result<(), Refusal> {
    let share = memory_share(resources, gpus.len());
    if !user.admin && mem_mb > share {
        return Err(Refusal::Invalid(format!(
            "Requested memory {mem_mb} MB exceeds {share} MB, the share of GPU IDs {gpus:?}; \
             only administrators may ask for more."
        )));
    }
    Ok(())
}

/// Refuses memory beyond what `others` leave of the node (design §6.4).
fn check_memory_left(
    mem_mb: u32,
    resources: &ResourceRow,
    others: &[ReservationRow],
) -> Result<(), Refusal> {
    let held: u64 = others.iter().map(|row| u64::from(row.mem_mb)).sum();
    let left = u64::from(resources.total_mem_mb).saturating_sub(held);
    if u64::from(mem_mb) > left {
        return Err(Refusal::Invalid(format!(
            "Requested memory {mem_mb} MB exceeds what the other reservations leave of the \
             node's {} MB: at most {left} MB.",
            resources.total_mem_mb
        )));
    }
    Ok(())
}

/// The default memory of a reservation of `gpus` GPUs, at least 1 MB.
fn memory_share(resources: &ResourceRow, gpus: usize) -> u32 {
    default_mem_mb(resources.total_mem_mb, gpus, resources.gpu_ids.len()).max(1)
}

/// The index of reservation `name` in `rows`.
fn position(rows: &[ReservationRow], name: &str) -> Result<usize, Refusal> {
    rows.iter()
        .position(|row| row.name == name)
        .ok_or_else(|| Refusal::NotFound(format!("Reservation {} not found.", py_repr(name))))
}

/// `reservation 'name' (owner 'user', until …)`, as a refusal names another reservation.
fn describe(row: &ReservationRow) -> String {
    format!("reservation {} ({})", py_repr(&row.name), terms(row))
}

/// `owner 'user', until …`.
fn terms(row: &ReservationRow) -> String {
    let end = match (row.expires_at, row.duration_sec) {
        (Some(time), _) => format!("until {}", shown(time)),
        (None, Some(sec)) => format!("for {sec} s once active"),
        (None, None) => "without end".to_owned(),
    };
    format!("owner {}, {end}", py_repr(&row.owner))
}

/// A time to the second, in UTC.
fn shown(time: Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn status_name(status: ReservationStatus) -> &'static str {
    match status {
        ReservationStatus::Pending => "pending",
        ReservationStatus::Active => "active",
    }
}
