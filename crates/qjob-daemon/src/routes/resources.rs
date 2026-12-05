//! Resource configuration and usage.

use std::collections::HashSet;

use axum::extract::State;
use qjob_api::problem::Problem;
use qjob_api::reservation::SharedPoolResponse;
use qjob_api::resource::{NumaNodeResponse, ResourceResponse, ResourceUpdateRequest};
use qjob_core::gpu_blocks::max_contiguous_run;
use qjob_core::scope::shared_limits;
use qjob_core::units::py_repr;
use qjob_db::{
    JobRow, ReservationRow, ResourceRow, active_jobs, list_reservations, lock_resources,
};

use crate::auth::{AdminUser, CurrentUser};
use crate::error::ApiError;
use crate::extract::Json;
use crate::reservations::{core_reservations, holders_among, node_limits};
use crate::state::{AppState, HostInfo};
use crate::topology::warn_unknown_cpus;

const NO_MEMORY_CONTROLLER: &str =
    "Memory limits cannot be enforced: the memory cgroup controller is not available.";

/// The resource pool, what the active jobs hold of it, how it lies on the host's NUMA nodes, and
/// the shared pool the `reservations` leave.
///
/// `active` are the running and cancelling jobs. Usage is summed from their requests and
/// assigned IDs. Memory limits count as enforced only when configured and the host can.
#[must_use]
pub fn resource_response(
    row: &ResourceRow,
    active: &[JobRow],
    reservations: &[ReservationRow],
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
                free_cpus: count(free_cpus),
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
        total_gpus: count(row.gpu_ids.len()),
        total_mem_mb: row.total_mem_mb,
        max_walltime_sec: row.max_walltime_sec,
        gpu_ids: row.gpu_ids.clone(),
        used_cpus: active.iter().map(|job| job.req_cpus).sum(),
        used_gpus: active.iter().map(|job| job.req_gpus).sum(),
        used_mem_mb: active.iter().map(|job| job.req_mem_mb).sum(),
        max_contiguous_free_gpus: count(max_contiguous_run(free_gpu_ids.iter().copied())),
        free_gpu_ids,
        enforce_mem: row.enforce_mem,
        mem_enforced: row.enforce_mem && memory_controller(host),
        numa_nodes,
        reservation_mode: row.reservation_mode.into(),
        reservation_max_gpus: row.reservation_max_gpus,
        reservation_max_sec: row.reservation_max_sec,
        shared: Some(shared_pool(
            row,
            active,
            reservations,
            &cpus_in_use,
            &gpus_in_use,
        )),
    }
}

/// The part of the node no reservation holds, pending ones included.
///
/// Its IDs count as used whoever holds them; its memory counts the jobs it started, as the
/// scheduler does.
fn shared_pool(
    row: &ResourceRow,
    active: &[JobRow],
    reservations: &[ReservationRow],
    cpus_in_use: &HashSet<u32>,
    gpus_in_use: &HashSet<u32>,
) -> SharedPoolResponse {
    let limits = shared_limits(&node_limits(row), &core_reservations(reservations));
    let mut gpu_ids = limits.gpu_ids;
    gpu_ids.sort_unstable();
    let free_gpu_ids: Vec<u32> = gpu_ids
        .iter()
        .copied()
        .filter(|gpu| !gpus_in_use.contains(gpu))
        .collect();
    SharedPoolResponse {
        cpus: count(limits.cpu_ids.len()),
        mem_mb: limits.total_mem_mb,
        used_cpus: count(
            limits
                .cpu_ids
                .iter()
                .filter(|cpu| cpus_in_use.contains(cpu))
                .count(),
        ),
        used_gpus: count(gpu_ids.len() - free_gpu_ids.len()),
        used_mem_mb: holders_among(active, reservations)
            .iter()
            .filter(|holder| holder.started_by.is_none())
            .map(|holder| holder.job.mem_mb)
            .sum(),
        max_contiguous_free_gpus: count(max_contiguous_run(free_gpu_ids.iter().copied())),
        gpu_ids,
        free_gpu_ids,
    }
}

/// A count as the API reports it.
fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn memory_controller(host: &HostInfo) -> bool {
    host.controllers.is_some_and(|c| c.memory)
}

/// Get resource availability
///
/// The configured pool, what running jobs hold of it, the layout per NUMA node, the reservation
/// settings and the shared pool the reservations leave.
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
    let reservations = list_reservations(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(resource_response(
        &row,
        &active,
        &reservations,
        &state.host,
    )))
}

/// Update resource limits (admin)
///
/// Only the fields that are set change. `total_gpus` alone makes the GPU IDs `0..total_gpus`; a
/// reservation limit of 0 removes it. Enabling memory enforcement is refused when the host has no
/// memory controller, and so is a change that takes IDs or memory a reservation holds.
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
        (status = CONFLICT, description = "The change would stop managing reserved IDs or leave \
         less memory than the reservations hold.",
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
    let before = lock_resources(&mut tx).await?;
    if request.enforce_mem == Some(true) && !before.enforce_mem && !memory_controller(&state.host) {
        return Err(ApiError::BadRequest(NO_MEMORY_CONTROLLER.to_owned()));
    }
    let mut row = before.clone();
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
    if let Some(mode) = request.reservation_mode {
        row.reservation_mode = mode.into();
    }
    if let Some(gpus) = request.reservation_max_gpus {
        row.reservation_max_gpus = (gpus > 0).then_some(gpus);
    }
    if let Some(sec) = request.reservation_max_sec {
        row.reservation_max_sec = (sec > 0).then_some(sec);
    }
    let reservations = list_reservations(&mut *tx).await?;
    refuse_taking_reserved(&before, &row, &reservations)?;
    qjob_db::update_resources(&mut tx, &row).await?;
    let active = active_jobs(&mut *tx).await?;
    tx.commit().await?;
    if request.total_cpus.is_some() {
        warn_unknown_cpus(&state.host.topology, row.total_cpus);
    }
    state.engine.wake();
    Ok(Json(resource_response(
        &row,
        &active,
        &reservations,
        &state.host,
    )))
}

/// Refuses going from `before` to `after` when that stops managing an ID one of the
/// `reservations` holds, or shrinks the memory below what they hold together (design §6.10).
fn refuse_taking_reserved(
    before: &ResourceRow,
    after: &ResourceRow,
    reservations: &[ReservationRow],
) -> Result<(), ApiError> {
    let dropped_cpus = after.total_cpus..before.total_cpus;
    let held: Vec<String> = reservations
        .iter()
        .filter_map(|reservation| {
            let gpus: Vec<u32> = reservation
                .gpu_ids
                .iter()
                .copied()
                .filter(|gpu| before.gpu_ids.contains(gpu) && !after.gpu_ids.contains(gpu))
                .collect();
            let cpus: Vec<u32> = reservation
                .cpu_ids
                .iter()
                .copied()
                .filter(|cpu| dropped_cpus.contains(cpu))
                .collect();
            let ids: Vec<String> = [("GPU", gpus), ("CPU", cpus)]
                .into_iter()
                .filter(|(_, ids)| !ids.is_empty())
                .map(|(kind, ids)| format!("{kind} IDs {}", id_list(&ids)))
                .collect();
            (!ids.is_empty()).then(|| {
                format!(
                    "{} of reservation {}",
                    ids.join(" and "),
                    py_repr(&reservation.name)
                )
            })
        })
        .collect();
    if !held.is_empty() {
        return Err(ApiError::Conflict(format!(
            "The change would stop managing reserved IDs: {}. Change or release those \
             reservations first.",
            held.join(", ")
        )));
    }

    let reserved: u64 = reservations.iter().map(|r| u64::from(r.mem_mb)).sum();
    if after.total_mem_mb < before.total_mem_mb && u64::from(after.total_mem_mb) < reserved {
        let each: Vec<String> = reservations
            .iter()
            .map(|r| format!("reservation {} {} MB", py_repr(&r.name), r.mem_mb))
            .collect();
        return Err(ApiError::Conflict(format!(
            "The reservations hold {reserved} MB in all, more than total_mem_mb {}: {}. Set \
             total_mem_mb to at least {reserved}, or shrink or release reservations first.",
            after.total_mem_mb,
            each.join(", ")
        )));
    }
    Ok(())
}

/// `ids` as `[1, 2, 3]`.
fn id_list(ids: &[u32]) -> String {
    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
    format!("[{}]", ids.join(", "))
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
        let r = resource_response(&row(), &active, &[], &host(two_nodes(), None));
        assert_eq!((r.used_cpus, r.used_gpus, r.used_mem_mb), (3, 1, 1536));
        assert_eq!(r.free_gpu_ids, [0, 2, 3]);
        assert_eq!(r.max_contiguous_free_gpus, 2);
        assert_eq!(r.gpu_ids, [3, 1, 0, 2]);
        assert_eq!(r.total_gpus, 4);
        assert_eq!(r.max_walltime_sec, Some(60));
    }

    #[test]
    fn without_reservations_the_shared_pool_is_the_node() {
        let active = [
            job(JobStatus::Running, &[0, 1], &[1], 1024),
            job(JobStatus::Cancelling, &[2], &[], 512),
        ];
        let r = resource_response(&row(), &active, &[], &host(two_nodes(), None));
        assert_eq!(
            r.shared,
            Some(SharedPoolResponse {
                cpus: r.total_cpus,
                gpu_ids: vec![0, 1, 2, 3],
                mem_mb: r.total_mem_mb,
                used_cpus: r.used_cpus,
                used_gpus: r.used_gpus,
                used_mem_mb: r.used_mem_mb,
                free_gpu_ids: r.free_gpu_ids.clone(),
                max_contiguous_free_gpus: r.max_contiguous_free_gpus,
            })
        );
    }

    #[test]
    fn numa_nodes_report_devices_and_free_capacity() {
        let active = [job(JobStatus::Running, &[0, 2], &[1, 2], 1)];
        let r = resource_response(&row(), &active, &[], &host(two_nodes(), None));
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
        let r = resource_response(&small, &[], &[], &host(two_nodes(), None));
        assert_eq!(r.numa_nodes[0].cpus, [0, 1]);
        assert_eq!(r.numa_nodes[1].cpus, [2]);
        assert_eq!(r.numa_nodes[0].gpus, [0]);
        assert_eq!(r.numa_nodes[1].gpus, [2]);
    }

    #[test]
    fn enforcement_needs_the_setting_and_the_controller() {
        let on = |memory| {
            resource_response(&row(), &[], &[], &host(Topology::flat(4, &[0]), memory)).mem_enforced
        };
        assert!(!on(None));
        assert!(!on(Some(false)));
        assert!(on(Some(true)));
        let mut off = row();
        off.enforce_mem = false;
        let r = resource_response(&off, &[], &[], &host(Topology::flat(4, &[0]), Some(true)));
        assert!(!r.enforce_mem && !r.mem_enforced);
    }
}
