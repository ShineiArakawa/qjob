//! Job submission, listing and log types.

use jiff::Timestamp;
use qjob_core::job::{FailReason, JobStatus};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::reservation::WaitReason;

/// Default page size of `GET /jobs`.
pub const DEFAULT_JOB_LIST_LIMIT: u32 = 100;
/// Largest page size accepted by `GET /jobs`.
pub const MAX_JOB_LIST_LIMIT: u32 = 1000;
/// Default number of log bytes returned by `GET /jobs/{id}/log`.
pub const DEFAULT_LOG_MAX_BYTES: u64 = 1 << 20;
/// Largest number of log bytes accepted by `GET /jobs/{id}/log`.
pub const MAX_LOG_MAX_BYTES: u64 = 16 << 20;

fn default_sort() -> String {
    "submitted".into()
}

fn default_limit() -> u32 {
    DEFAULT_JOB_LIST_LIMIT
}

fn default_stream() -> String {
    "stdout".into()
}

fn default_max_bytes() -> u64 {
    DEFAULT_LOG_MAX_BYTES
}

/// Request body of `POST /jobs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobSubmitRequest {
    /// Absolute path of the job script on the server.
    pub script_path: String,
    /// Working directory of the job.
    #[serde(default)]
    pub workdir: Option<String>,
    /// Directive arguments in argv form that override the script's `#QJOB` lines.
    #[serde(default)]
    pub overrides: Vec<String>,
}

/// Full representation of a job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobResponse {
    /// Job ID, 12 hexadecimal digits.
    pub id: String,
    /// Submitting user.
    pub user: String,
    /// Job name from the `--name` directive.
    pub name: Option<String>,
    /// Lifecycle status.
    #[schema(value_type = String)]
    pub status: JobStatus,
    /// Requested CPU cores.
    pub req_cpus: u32,
    /// Requested GPUs.
    pub req_gpus: u32,
    /// Requested memory in megabytes.
    pub req_mem_mb: u32,
    /// Scheduling priority (0-100).
    pub priority: u8,
    /// Submission time.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub submitted_at: Option<Timestamp>,
    /// Start time.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub started_at: Option<Timestamp>,
    /// End time.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub finished_at: Option<Timestamp>,
    /// Process exit code.
    pub exit_code: Option<i32>,
    /// Path of the stdout log file.
    pub log_stdout: Option<String>,
    /// Path of the stderr log file.
    pub log_stderr: Option<String>,
    /// Working directory of the job.
    pub workdir: Option<String>,
    /// Walltime limit in seconds.
    #[serde(default)]
    pub walltime_sec: Option<u32>,
    /// CPU cores assigned to the job.
    #[serde(default)]
    pub assigned_cpus: Vec<u32>,
    /// GPUs assigned to the job.
    #[serde(default)]
    pub assigned_gpus: Vec<u32>,
    /// Why the job failed, if it did.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub fail_reason: Option<FailReason>,
    /// Peak memory in megabytes; null when it could not be sampled.
    #[serde(default)]
    pub peak_mem_mb: Option<u32>,
    /// Absolute path of the job script; null from servers that do not send it.
    #[serde(default)]
    pub script_path: Option<String>,
    /// Reservation the job waits for or runs in; null for the shared pool.
    #[serde(default)]
    pub reservation: Option<String>,
    /// Why a queued job is not running; null when it is not queued.
    #[serde(default)]
    pub wait_reason: Option<WaitReason>,
}

/// Page of jobs returned by `GET /jobs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobListResponse {
    /// Jobs in this page.
    pub jobs: Vec<JobResponse>,
    /// Number of matching jobs before pagination.
    pub total: u64,
    /// Page size used.
    pub limit: u32,
    /// Number of matching jobs skipped.
    pub offset: u64,
}

/// Query parameters of `GET /jobs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct JobListQuery {
    /// Only jobs of this user; without it, the caller's own.
    #[serde(default)]
    pub user: Option<String>,
    /// Include jobs of all users, unless `user` names one.
    #[serde(default)]
    pub all_users: bool,
    /// Comma-separated statuses to include.
    #[serde(default)]
    pub state: Option<String>,
    /// Only jobs submitted at or after this time.
    #[serde(default, deserialize_with = "crate::timestamp::deserialize")]
    #[param(value_type = Option<String>, format = DateTime)]
    pub since: Option<Timestamp>,
    /// Sort key.
    #[serde(default = "default_sort")]
    #[param(default = "submitted")]
    pub sort: String,
    /// Page size (1 to 1000).
    #[serde(default = "default_limit")]
    #[param(default = 100, minimum = 1, maximum = 1000)]
    pub limit: u32,
    /// Number of matching jobs to skip.
    #[serde(default)]
    pub offset: u64,
}

/// Query parameters of `GET /jobs/{job_id}/log`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct JobLogQuery {
    /// Stream to read: `stdout` or `stderr`.
    #[serde(default = "default_stream")]
    #[param(default = "stdout")]
    pub stream: String,
    /// Maximum number of bytes returned from the end of the log.
    #[serde(default = "default_max_bytes")]
    #[param(default = 1_048_576, minimum = 1, maximum = 16_777_216)]
    pub max_bytes: u64,
}

/// Log tail of one job stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobLogResponse {
    /// Job ID.
    pub job_id: String,
    /// Stream the content belongs to.
    pub stream: String,
    /// Log text.
    pub content: String,
}
