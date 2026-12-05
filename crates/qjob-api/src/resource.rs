//! Resource configuration and usage types.

use qjob_core::units::DB_INT_MAX;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::reservation::{ReservationMode, SharedPoolResponse};

/// Most CPUs `total_cpus` may name: the most Linux numbers.
pub const MAX_CPUS: u32 = 8192;
/// Most GPUs `total_gpus` may name.
pub const MAX_GPUS: u32 = 1024;

/// One NUMA node with its devices and free capacity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct NumaNodeResponse {
    /// Node ID.
    pub id: u32,
    /// CPU cores of the node.
    pub cpus: Vec<u32>,
    /// GPUs attached to the node.
    pub gpus: Vec<u32>,
    /// Free CPU cores on the node.
    pub free_cpus: u32,
    /// Free GPUs on the node.
    pub free_gpus: Vec<u32>,
}

/// Resource configuration and current usage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ResourceResponse {
    /// Configured CPU cores.
    pub total_cpus: u32,
    /// Configured GPUs.
    pub total_gpus: u32,
    /// Configured memory in megabytes.
    pub total_mem_mb: u32,
    /// Walltime ceiling in seconds, if any.
    pub max_walltime_sec: Option<u32>,
    /// Configured GPU IDs.
    pub gpu_ids: Vec<u32>,
    /// CPU cores held by running jobs.
    pub used_cpus: u32,
    /// GPUs held by running jobs.
    pub used_gpus: u32,
    /// Memory held by running jobs in megabytes.
    pub used_mem_mb: u32,
    /// Free GPU IDs, ascending.
    #[serde(default)]
    pub free_gpu_ids: Vec<u32>,
    /// Longest run of consecutive IDs in `free_gpu_ids`.
    #[serde(default)]
    pub max_contiguous_free_gpus: u32,
    /// Whether memory limits are configured to be enforced.
    #[serde(default)]
    pub enforce_mem: bool,
    /// Whether memory limits are actually in effect.
    #[serde(default)]
    pub mem_enforced: bool,
    /// Per-NUMA-node layout and free capacity.
    #[serde(default)]
    pub numa_nodes: Vec<NumaNodeResponse>,
    /// Who may create reservations.
    #[serde(default)]
    pub reservation_mode: ReservationMode,
    /// Most GPUs one reservation may hold; null for no limit.
    #[serde(default)]
    pub reservation_max_gpus: Option<u32>,
    /// Longest duration of one reservation in seconds; null for no limit.
    #[serde(default)]
    pub reservation_max_sec: Option<u32>,
    /// The part of the node no reservation holds.
    #[serde(default)]
    pub shared: Option<SharedPoolResponse>,
}

/// Request body of `PUT /resources`; only the fields that are set change.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ResourceUpdateRequest {
    /// New CPU core count (1 to 8192).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cpus: Option<u32>,
    /// New GPU count (at most 1024).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_gpus: Option<u32>,
    /// New GPU ID list (at most 1024 IDs, each up to 2147483647).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_ids: Option<Vec<u32>>,
    /// New memory in megabytes (1 to 2147483647).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_mem_mb: Option<u32>,
    /// New walltime ceiling in seconds (1 to 2147483647).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_walltime_sec: Option<u32>,
    /// Enable or disable memory enforcement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforce_mem: Option<bool>,
    /// Who may create reservations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_mode: Option<ReservationMode>,
    /// Most GPUs one reservation may hold; 0 removes the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_max_gpus: Option<u32>,
    /// Longest duration of one reservation in seconds; 0 removes the limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_max_sec: Option<u32>,
}

impl ResourceUpdateRequest {
    /// Checks the request, returning the error message on failure.
    ///
    /// # Errors
    ///
    /// Returns the message when no field is set, a positive-only field is zero, a field is above
    /// its bound ([`MAX_CPUS`], [`MAX_GPUS`] also for the length of `gpu_ids`, else what the
    /// database stores), `gpu_ids` has duplicates, or `total_gpus` disagrees with `gpu_ids`.
    pub fn validate(&self) -> Result<(), String> {
        if self.total_cpus.is_none()
            && self.total_gpus.is_none()
            && self.gpu_ids.is_none()
            && self.total_mem_mb.is_none()
            && self.max_walltime_sec.is_none()
            && self.enforce_mem.is_none()
            && self.reservation_mode.is_none()
            && self.reservation_max_gpus.is_none()
            && self.reservation_max_sec.is_none()
        {
            return Err(
                "At least one of total_cpus, total_gpus, gpu_ids, total_mem_mb, \
                 max_walltime_sec, enforce_mem, reservation_mode, reservation_max_gpus, \
                 reservation_max_sec must be set."
                    .into(),
            );
        }
        for (name, value) in [
            ("total_cpus", self.total_cpus),
            ("total_mem_mb", self.total_mem_mb),
            ("max_walltime_sec", self.max_walltime_sec),
        ] {
            if value == Some(0) {
                return Err(format!("{name} must be greater than 0."));
            }
        }
        let gpu_ids_max = self.gpu_ids.iter().flatten().max().copied();
        for (name, value, max) in [
            ("total_cpus", self.total_cpus, MAX_CPUS),
            ("total_gpus", self.total_gpus, MAX_GPUS),
            ("gpu_ids", gpu_ids_max, DB_INT_MAX),
            ("total_mem_mb", self.total_mem_mb, DB_INT_MAX),
            ("max_walltime_sec", self.max_walltime_sec, DB_INT_MAX),
            ("reservation_max_gpus", self.reservation_max_gpus, MAX_GPUS),
            ("reservation_max_sec", self.reservation_max_sec, DB_INT_MAX),
        ] {
            if value.is_some_and(|value| value > max) {
                return Err(format!("{name} must be at most {max}."));
            }
        }
        if let Some(ids) = &self.gpu_ids
            && !u32::try_from(ids.len()).is_ok_and(|count| count <= MAX_GPUS)
        {
            return Err(format!("gpu_ids must name at most {MAX_GPUS} GPUs."));
        }
        if let Some(ids) = &self.gpu_ids {
            let mut sorted = ids.clone();
            sorted.sort_unstable();
            sorted.dedup();
            if sorted.len() != ids.len() {
                return Err("gpu_ids must not contain duplicates.".into());
            }
        }
        if let (Some(total), Some(ids)) = (self.total_gpus, &self.gpu_ids)
            && usize::try_from(total) != Ok(ids.len())
        {
            return Err("total_gpus must match the number of gpu_ids when both are set.".into());
        }
        Ok(())
    }
}
