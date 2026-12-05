//! Resource configuration and usage.

use std::collections::HashSet;

use axum::extract::State;
use qjob_api::problem::Problem;
use qjob_api::reservation::ReservationMode;
use qjob_api::resource::{NumaNodeResponse, ResourceResponse, ResourceUpdateRequest};
use qjob_core::gpu_blocks::max_contiguous_run;
use qjob_db::{JobRow, ResourceRow, active_jobs, lock_resources};

use crate::auth::{AdminUser, CurrentUser};
use crate::error::ApiError;
use crate::extract::Json;
use crate::state::{AppState, HostInfo};
use crate::topology::warn_unknown_cpus;

const NO_MEMORY_CONTROLLER: &str =
    "Memory limits cannot be enforced: the memory cgroup controller is not available.";

/// The resource pool, what the active jobs hold of it, and how it lies on the host's NUMA nodes.
///
/// `active` are the running and cancelling jobs. Usage is summed from their requests and
/// assigned IDs. Memory limits count as enforced only when configured and the host can.
#[must_use]
pub fn resource_response(
    row: &ResourceRow,
    active: &[JobRow],
    host: &HostInfo,
) -> ResourceResponse {
    let cpus_in_use: HashSet<u32> = active
        .iter()
        .flat_map(|job| job.assigned_cpus.iter().copied())
        .collect();
    let gpus_in_use: HashSet<u32> = active
        .iter()
        .flat_map(|job| job.assigned_gpus.iter().copied())
        .collect();
    let mut free_gpu_ids: Vec<u32> = row
        .gpu_ids
        .iter()
        .copied()
        .filter(|gpu| !gpus_in_use.contains(gpu))
        .collect();
    free_gpu_ids.sort_unstable();

    let numa_nodes = host
        .topology
        .managed(row.total_cpus, &row.gpu_ids)
        .nodes
        .iter()
        .map(|node| {
            let cpus: Vec<u32> = node.cores.iter().flatten().copied().collect();
            let free_cpus = cpus.iter().filter(|c| !cpus_in_use.contains(c)).count();
            NumaNodeResponse {
                id: node.id,
                free_cpus: u32::try_from(free_cpus).unwrap_or(u32::MAX),
                free_gpus: node
                    .gpus
                    .iter()
                    .copied()
                    .filter(|gpu| !gpus_in_use.contains(gpu))
                    .collect(),
                gpus: node.gpus.clone(),
                cpus,
            }
        })
        .collect();

    ResourceResponse {
        total_cpus: row.total_cpus,
        total_gpus: u32::try_from(row.gpu_ids.len()).unwrap_or(u32::MAX),
        total_mem_mb: row.total_mem_mb,
        max_walltime_sec: row.max_walltime_sec,
        gpu_ids: row.gpu_ids.clone(),
        used_cpus: active.iter().map(|job| job.req_cpus).sum(),
        used_gpus: active.iter().map(|job| job.req_gpus).sum(),
        used_mem_mb: active.iter().map(|job| job.req_mem_mb).sum(),
        max_contiguous_free_gpus: u32::try_from(max_contiguous_run(free_gpu_ids.iter().copied()))
            .unwrap_or(u32::MAX),
        free_gpu_ids,
        enforce_mem: row.enforce_mem,
        mem_enforced: row.enforce_mem && memory_controller(host),
        numa_nodes,
        reservation_mode: ReservationMode::Admin,
        reservation_max_gpus: None,
        reservation_max_sec: None,
        shared: None,
    }
}

fn memory_controller(host: &HostInfo) -> bool {
    host.controllers.is_some_and(|c| c.memory)
}

/// Get resource availability
///
/// The configured pool, what running jobs hold of it, and the layout per NUMA node.
#[utoipa::path(
    get,
    path = "/resources",
    tag = "resources",
    responses((status = OK, description = "The pool and its usage.", body = ResourceResponse)),
)]
pub(super) async fn get_resources(
    State(state): State<AppState>,
    _user: CurrentUser,
) -> Result<Json<ResourceResponse>, ApiError> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let row = qjob_db::get_resources(&mut *tx).await?;
    let active = active_jobs(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(resource_response(&row, &active, &state.host)))
}

/// Update resource limits (admin)
///
/// Only the fields that are set change. `total_gpus` alone makes the GPU IDs `0..total_gpus`.
/// Enabling memory enforcement is refused when the host has no memory controller.
#[utoipa::path(
    put,
    path = "/resources",
    tag = "resources",
    request_body = ResourceUpdateRequest,
    responses(
        (status = OK, description = "The pool after the update.", body = ResourceResponse),
        (status = BAD_REQUEST, description = "Memory enforcement cannot be enabled on this host.",
         body = Problem, content_type = "application/problem+json"),
        (status = FORBIDDEN, description = "The caller is not an admin.",
         body = Problem, content_type = "application/problem+json"),
        (status = UNPROCESSABLE_ENTITY, description = "The body is malformed or inconsistent.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn update_resources(
    State(state): State<AppState>,
    _admin: AdminUser,
    Json(request): Json<ResourceUpdateRequest>,
) -> Result<Json<ResourceResponse>, ApiError> {
    request.validate().map_err(ApiError::Unprocessable)?;
    let mut tx = state.pool.begin().await?;
    let mut row = lock_resources(&mut tx).await?;
    if request.enforce_mem == Some(true) && !row.enforce_mem && !memory_controller(&state.host) {
        return Err(ApiError::BadRequest(NO_MEMORY_CONTROLLER.to_owned()));
    }
    if let Some(cpus) = request.total_cpus {
        row.total_cpus = cpus;
    }
    if let Some(total) = request.total_gpus {
        row.gpu_ids = (0..total).collect();
    }
    if let Some(ids) = request.gpu_ids {
        row.gpu_ids = ids;
    }
    if let Some(mem) = request.total_mem_mb {
        row.total_mem_mb = mem;
    }
    if let Some(walltime) = request.max_walltime_sec {
        row.max_walltime_sec = Some(walltime);
    }
    if let Some(enforce) = request.enforce_mem {
        row.enforce_mem = enforce;
    }
    qjob_db::update_resources(&mut tx, &row).await?;
    let active = active_jobs(&mut *tx).await?;
    tx.commit().await?;
    if request.total_cpus.is_some() {
        warn_unknown_cpus(&state.host.topology, row.total_cpus);
    }
    state.engine.wake();
    Ok(Json(resource_response(&row, &active, &state.host)))
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use qjob_core::job::{JobId, JobStatus};
    use qjob_core::reservation::ReservationMode;
    use qjob_core::topology::{NumaNode, Topology};
    use qjob_supervisor::cgroup::Controllers;

    use super::*;

    fn row() -> ResourceRow {
        ResourceRow {
            total_cpus: 4,
            gpu_ids: vec![3, 1, 0, 2],
            total_mem_mb: 8192,
            max_walltime_sec: Some(60),
            enforce_mem: true,
            reservation_mode: ReservationMode::Admin,
            reservation_max_gpus: None,
            reservation_max_sec: None,
            updated_at: Timestamp::UNIX_EPOCH,
        }
    }

    fn job(status: JobStatus, cpus: &[u32], gpus: &[u32], mem: u32) -> JobRow {
        JobRow {
            id: JobId::generate(),
            username: "alice".into(),
            name: None,
            script_path: "/job.sh".into(),
            workdir: None,
            status,
            fail_reason: None,
            req_cpus: u32::try_from(cpus.len()).unwrap(),
            req_gpus: u32::try_from(gpus.len()).unwrap(),
            req_mem_mb: mem,
            walltime_sec: None,
            priority: 50,
            submitted_at: Timestamp::UNIX_EPOCH,
            started_at: None,
            finished_at: None,
            exit_code: None,
            assigned_cpus: cpus.to_vec(),
            assigned_gpus: gpus.to_vec(),
            peak_mem_mb: None,
            log_stdout: None,
            log_stderr: None,
            reservation_id: None,
        }
    }

    fn two_nodes() -> Topology {
        let node = |id, cpus: [u32; 2], gpus: [u32; 2]| NumaNode {
            id,
            cores: cpus.iter().map(|&c| vec![c]).collect(),
            gpus: gpus.to_vec(),
            distances: Vec::new(),
        };
        Topology {
            nodes: vec![node(0, [0, 1], [0, 1]), node(1, [2, 3], [2, 3])],
            floating_gpus: Vec::new(),
        }
    }

    fn host(topology: Topology, memory: Option<bool>) -> HostInfo {
        HostInfo {
            topology,
            controllers: memory.map(|memory| Controllers {
                cpuset: false,
                memory,
            }),
        }
    }

    #[test]
    fn usage_and_free_ids_come_from_the_active_jobs() {
        let active = [
            job(JobStatus::Running, &[0, 1], &[1], 1024),
            job(JobStatus::Cancelling, &[2], &[], 512),
        ];
        let r = resource_response(&row(), &active, &host(two_nodes(), None));
        assert_eq!((r.used_cpus, r.used_gpus, r.used_mem_mb), (3, 1, 1536));
        assert_eq!(r.free_gpu_ids, [0, 2, 3]);
        assert_eq!(r.max_contiguous_free_gpus, 2);
        assert_eq!(r.gpu_ids, [3, 1, 0, 2]);
        assert_eq!(r.total_gpus, 4);
        assert_eq!(r.max_walltime_sec, Some(60));
    }

    #[test]
    fn numa_nodes_report_devices_and_free_capacity() {
        let active = [job(JobStatus::Running, &[0, 2], &[1, 2], 1)];
        let r = resource_response(&row(), &active, &host(two_nodes(), None));
        let [a, b] = r.numa_nodes.as_slice() else {
            panic!("two nodes")
        };
        assert_eq!((a.id, &a.cpus, &a.gpus), (0, &vec![0, 1], &vec![0, 1]));
        assert_eq!((a.free_cpus, &a.free_gpus), (1, &vec![0]));
        assert_eq!((b.id, &b.cpus, &b.gpus), (1, &vec![2, 3], &vec![2, 3]));
        assert_eq!((b.free_cpus, &b.free_gpus), (1, &vec![3]));
    }

    #[test]
    fn nodes_are_limited_to_the_configured_pool() {
        let mut small = row();
        small.total_cpus = 3;
        small.gpu_ids = vec![0, 2];
        let r = resource_response(&small, &[], &host(two_nodes(), None));
        assert_eq!(r.numa_nodes[0].cpus, [0, 1]);
        assert_eq!(r.numa_nodes[1].cpus, [2]);
        assert_eq!(r.numa_nodes[0].gpus, [0]);
        assert_eq!(r.numa_nodes[1].gpus, [2]);
    }

    #[test]
    fn enforcement_needs_the_setting_and_the_controller() {
        let on = |memory| {
            resource_response(&row(), &[], &host(Topology::flat(4, &[0]), memory)).mem_enforced
        };
        assert!(!on(None));
        assert!(!on(Some(false)));
        assert!(on(Some(true)));
        let mut off = row();
        off.enforce_mem = false;
        let r = resource_response(&off, &[], &host(Topology::flat(4, &[0]), Some(true)));
        assert!(!r.enforce_mem && !r.mem_enforced);
    }
}
