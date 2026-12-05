//! Reservation request and response types (design §9).

use jiff::Timestamp;
use qjob_core::reservation as core;
use qjob_core::scope;
use qjob_core::units::DB_INT_MAX;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::resource::{MAX_CPUS, MAX_GPUS};

/// Lifecycle status of a reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReservationStatus {
    /// Waiting for its GPUs to become free.
    Pending,
    /// Holding its resources.
    Active,
}

/// Who may create and manage reservations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum ReservationMode {
    /// Administrators only.
    #[default]
    #[serde(rename = "admin")]
    Admin,
    /// Any user, for a reservation they own.
    #[serde(rename = "self")]
    SelfService,
}

impl From<core::ReservationMode> for ReservationMode {
    fn from(mode: core::ReservationMode) -> Self {
        match mode {
            core::ReservationMode::Admin => Self::Admin,
            core::ReservationMode::SelfService => Self::SelfService,
        }
    }
}

impl From<ReservationMode> for core::ReservationMode {
    fn from(mode: ReservationMode) -> Self {
        match mode {
            ReservationMode::Admin => Self::Admin,
            ReservationMode::SelfService => Self::SelfService,
        }
    }
}

/// Why a queued job is not running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// Its reservation has not become active yet.
    ReservationPending,
    /// It asks for more than its reservation holds.
    ExceedsReservation,
    /// It asks for more than the shared pool holds.
    ExceedsShared,
}

impl From<scope::WaitReason> for WaitReason {
    fn from(reason: scope::WaitReason) -> Self {
        match reason {
            scope::WaitReason::ReservationPending => Self::ReservationPending,
            scope::WaitReason::ExceedsReservation => Self::ExceedsReservation,
            scope::WaitReason::ExceedsShared => Self::ExceedsShared,
        }
    }
}

/// A running job that keeps a pending reservation from activating.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BlockerResponse {
    /// Job ID.
    pub job_id: String,
    /// Owner of the job.
    pub user: String,
    /// Reserved GPUs the job holds.
    pub gpus: Vec<u32>,
    /// Reserved CPU cores the job holds.
    pub cpus: Vec<u32>,
    /// When the job is expected to end, if known.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub ends_by: Option<Timestamp>,
}

/// One reservation with its usage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReservationResponse {
    /// Unique name.
    pub name: String,
    /// Owning user.
    pub owner: String,
    /// Users who may run jobs in it, the owner included, ascending.
    pub members: Vec<String>,
    /// Reserved GPU IDs, ascending.
    pub gpu_ids: Vec<u32>,
    /// Reserved CPU core IDs, ascending.
    pub cpu_ids: Vec<u32>,
    /// Reserved memory in megabytes.
    pub mem_mb: u32,
    /// Lifecycle status.
    pub status: ReservationStatus,
    /// Creation time.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
    /// Activation time; null while pending.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub activated_at: Option<Timestamp>,
    /// Expiry time; null for a reservation without end.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub expires_at: Option<Timestamp>,
    /// Length counted from activation in seconds; null when the end is a fixed time or absent.
    #[serde(default)]
    pub duration_sec: Option<u32>,
    /// Reserved GPUs held by running jobs.
    pub used_gpus: u32,
    /// Reserved CPU cores held by running jobs.
    pub used_cpus: u32,
    /// Memory counted against the reservation in megabytes.
    pub used_mem_mb: u32,
    /// Reserved GPU IDs that no job holds.
    pub free_gpu_ids: Vec<u32>,
    /// Jobs that keep it pending; empty once active.
    #[serde(default)]
    pub blockers: Vec<BlockerResponse>,
    /// Memory still missing before it can activate, in megabytes.
    #[serde(default)]
    pub mem_shortfall_mb: u32,
    /// When it is expected to activate; null while pending means no estimate.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub ready_by: Option<Timestamp>,
}

/// Response of `GET /reservations`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReservationListResponse {
    /// All reservations.
    pub reservations: Vec<ReservationResponse>,
    /// Who may create reservations.
    pub mode: ReservationMode,
    /// Most GPUs one reservation may hold; null for no limit.
    #[serde(default)]
    pub max_gpus: Option<u32>,
    /// Longest duration of one reservation in seconds; null for no limit.
    #[serde(default)]
    pub max_sec: Option<u32>,
}

/// Request body of `POST /reservations`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReservationCreateRequest {
    /// Name; generated when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Owner; the caller when omitted (administrators may name another user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Users who may run jobs in it.
    #[serde(default)]
    pub members: Vec<String>,
    /// Exact GPU IDs; exclusive with `gpus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_ids: Option<Vec<u32>>,
    /// Number of GPUs to pick; exclusive with `gpu_ids`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpus: Option<u32>,
    /// CPU cores; derived from the GPUs when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    /// Memory in megabytes; derived from the GPUs when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<u32>,
    /// Fixed end time.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::timestamp::deserialize"
    )]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub until: Option<Timestamp>,
    /// Length in seconds counted from activation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_sec: Option<u32>,
    /// Keep until released.
    #[serde(default)]
    pub forever: bool,
}

/// Request body of `PATCH /reservations/{name}`; only the fields that are set change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReservationUpdateRequest {
    /// New GPU ID list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_ids: Option<Vec<u32>>,
    /// New CPU core count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    /// New memory in megabytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<u32>,
    /// New fixed end time.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::timestamp::deserialize"
    )]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub until: Option<Timestamp>,
    /// New length in seconds counted from now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_sec: Option<u32>,
    /// Remove the end time.
    #[serde(default)]
    pub forever: bool,
    /// Users to add as members.
    #[serde(default)]
    pub add_members: Vec<String>,
    /// Users to remove from the members.
    #[serde(default)]
    pub remove_members: Vec<String>,
}

/// The shared pool: what no reservation holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SharedPoolResponse {
    /// CPU cores in the pool.
    pub cpus: u32,
    /// GPU IDs in the pool.
    pub gpu_ids: Vec<u32>,
    /// Memory in the pool in megabytes.
    pub mem_mb: u32,
    /// CPU cores held by running jobs.
    pub used_cpus: u32,
    /// GPUs held by running jobs.
    pub used_gpus: u32,
    /// Memory held by running jobs in megabytes.
    pub used_mem_mb: u32,
    /// Free GPU IDs, ascending.
    pub free_gpu_ids: Vec<u32>,
    /// Longest run of consecutive IDs in `free_gpu_ids`.
    pub max_contiguous_free_gpus: u32,
}

fn at_least_one(name: &str, value: Option<u32>) -> Result<(), String> {
    if value == Some(0) {
        return Err(format!("{name} must be greater than 0."));
    }
    Ok(())
}

fn at_most(name: &str, value: Option<u32>, max: u32) -> Result<(), String> {
    if value.is_some_and(|value| value > max) {
        return Err(format!("{name} must be at most {max}."));
    }
    Ok(())
}

fn check_gpu_ids(ids: &[u32]) -> Result<(), String> {
    if ids.is_empty() {
        return Err("gpu_ids must not be empty.".into());
    }
    if !u32::try_from(ids.len()).is_ok_and(|count| count <= MAX_GPUS) {
        return Err(format!("gpu_ids must name at most {MAX_GPUS} GPUs."));
    }
    at_most("gpu_ids", ids.iter().max().copied(), DB_INT_MAX)?;
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() != ids.len() {
        return Err("gpu_ids must not contain duplicates.".into());
    }
    Ok(())
}

/// Checks the sizes shared by create and update.
fn check_sizes(
    gpu_ids: Option<&[u32]>,
    cpus: Option<u32>,
    mem_mb: Option<u32>,
    for_sec: Option<u32>,
) -> Result<(), String> {
    if let Some(ids) = gpu_ids {
        check_gpu_ids(ids)?;
    }
    for (name, value) in [("cpus", cpus), ("mem_mb", mem_mb), ("for_sec", for_sec)] {
        at_least_one(name, value)?;
    }
    at_most("cpus", cpus, MAX_CPUS)?;
    at_most("mem_mb", mem_mb, DB_INT_MAX)?;
    at_most("for_sec", for_sec, DB_INT_MAX)
}

impl ReservationCreateRequest {
    /// Checks the request, returning the error message on failure.
    ///
    /// # Errors
    ///
    /// Returns the message when not exactly one of `gpu_ids` and `gpus` is set, not exactly one
    /// of `until`, `for_sec` and `forever` is set, `gpu_ids` is empty or has duplicates, a
    /// positive-only field is zero, or a field is above its bound ([`MAX_CPUS`], [`MAX_GPUS`],
    /// else what the database stores).
    pub fn validate(&self) -> Result<(), String> {
        if self.gpu_ids.is_some() == self.gpus.is_some() {
            return Err("Exactly one of gpu_ids and gpus must be set.".into());
        }
        let deadlines = usize::from(self.until.is_some())
            + usize::from(self.for_sec.is_some())
            + usize::from(self.forever);
        if deadlines != 1 {
            return Err("Exactly one of until, for_sec and forever must be set.".into());
        }
        at_least_one("gpus", self.gpus)?;
        at_most("gpus", self.gpus, MAX_GPUS)?;
        check_sizes(
            self.gpu_ids.as_deref(),
            self.cpus,
            self.mem_mb,
            self.for_sec,
        )
    }
}

impl ReservationUpdateRequest {
    /// Checks the request, returning the error message on failure.
    ///
    /// # Errors
    ///
    /// Returns the message when nothing is set, more than one of `until`, `for_sec` and `forever`
    /// is set, `gpu_ids` is empty or has duplicates, a positive-only field is zero, or a field is
    /// above its bound (as for [`ReservationCreateRequest::validate`]).
    pub fn validate(&self) -> Result<(), String> {
        let deadlines = usize::from(self.until.is_some())
            + usize::from(self.for_sec.is_some())
            + usize::from(self.forever);
        if deadlines > 1 {
            return Err("At most one of until, for_sec and forever may be set.".into());
        }
        if self.gpu_ids.is_none()
            && self.cpus.is_none()
            && self.mem_mb.is_none()
            && deadlines == 0
            && self.add_members.is_empty()
            && self.remove_members.is_empty()
        {
            return Err("At least one of gpu_ids, cpus, mem_mb, until, for_sec, forever, add_members, remove_members must be set.".into());
        }
        check_sizes(
            self.gpu_ids.as_deref(),
            self.cpus,
            self.mem_mb,
            self.for_sec,
        )
    }
}
