//! State shared by the request handlers.

use std::sync::Arc;

use qjob_core::topology::Topology;
use qjob_supervisor::cgroup::Controllers;
use sqlx::PgPool;

use crate::auth::AdminPolicy;
use crate::engine::EngineHandle;

/// What the daemon found out about the host at start-up.
#[derive(Clone, Debug)]
pub struct HostInfo {
    /// NUMA nodes, CPUs and GPUs.
    pub topology: Topology,
    /// Controllers of the job cgroup; cgroups are not used when `None`.
    pub controllers: Option<Controllers>,
}

/// Handler state; cheap to clone.
#[derive(Clone, Debug)]
pub struct AppState {
    /// Database connections.
    pub pool: PgPool,
    /// Event queue of the job engine.
    pub engine: EngineHandle,
    /// Who counts as an admin.
    pub admin: Arc<AdminPolicy>,
    /// The host's resources.
    pub host: Arc<HostInfo>,
}
