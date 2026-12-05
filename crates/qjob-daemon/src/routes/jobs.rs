//! Job submission, listing, lookup, cancellation and log tails.

use std::io::Read;
use std::path::{Path as FsPath, PathBuf};

use axum::extract::State;
use axum::http::StatusCode;
use jiff::Timestamp;
use qjob_api::job::{
    JobListQuery, JobListResponse, JobLogQuery, JobLogResponse, JobResponse, JobSubmitRequest,
    MAX_JOB_LIST_LIMIT, MAX_LOG_MAX_BYTES,
};
use qjob_api::problem::Problem;
use qjob_core::directive::{DirectiveError, parse_text, script_not_found, script_read_error};
use qjob_core::gpu_blocks::max_contiguous_run;
use qjob_core::job::{JobId, JobStatus};
use qjob_core::units::{DB_INT_MAX, py_repr};
use qjob_db::{
    JobFilter, JobRow, JobSort, NewJob, get_job, get_resources, insert_job, list_jobs, lock_job,
    mark_cancelled_queued, mark_cancelling,
};
use sqlx::PgPool;

use super::support::{account_uid, blocking};
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::extract::{Json, Path, Query};
use crate::jobenv::lookup_user;
use crate::logs::{LogError, open_guarded, read_tail};
use crate::state::AppState;

/// Primary-key collisions tolerated before giving up; a fresh ID is drawn each time.
const ID_ATTEMPTS: usize = 3;

/// `detail` of a 404 for `id`, whether it is unknown or not even a valid ID.
fn not_found(id: &str) -> ApiError {
    ApiError::NotFound(format!("Job {} not found.", py_repr(id)))
}

/// Most of a script that is read; `#QJOB` lines sit in its leading block.
const SCRIPT_HEAD_BYTES: u64 = 1 << 20;

fn not_regular(path: &FsPath) -> DirectiveError {
    DirectiveError::NotFound(format!("Script is not a regular file: {}", path.display()))
}

/// Reads the head of the script at `path` as the daemon, which may be root.
///
/// The open never blocks and only a regular file is read, so a FIFO or a device cannot pin a
/// thread or fill memory. Symbolic links are followed. Errors read like `parse_script`'s.
fn read_script_head(path: &FsPath) -> Result<String, DirectiveError> {
    let mut file = match open_guarded(path, true) {
        Ok(file) => file,
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(nix::libc::ENOENT | nix::libc::ENOTDIR)
            ) =>
        {
            return Err(script_not_found(path));
        }
        // Opening a socket fails with ENXIO; it is a non-regular file like a FIFO.
        Err(e) if e.raw_os_error() == Some(nix::libc::ENXIO) => {
            return Err(not_regular(path));
        }
        Err(e) => return Err(script_read_error(path, &e)),
    };
    let meta = file.metadata().map_err(|e| script_read_error(path, &e))?;
    if meta.is_dir() {
        let is_dir = std::io::Error::from_raw_os_error(nix::libc::EISDIR);
        return Err(script_read_error(path, &is_dir));
    }
    if !meta.is_file() {
        return Err(not_regular(path));
    }
    let mut head = Vec::new();
    file.by_ref()
        .take(SCRIPT_HEAD_BYTES)
        .read_to_end(&mut head)
        .map_err(|e| script_read_error(path, &e))?;
    Ok(String::from_utf8_lossy(&head).into_owned())
}

/// Submit a job
///
/// Reads the script on the server, parses its `#QJOB` lines, applies `overrides` on top and
/// queues the job as the caller.
#[utoipa::path(
    post,
    path = "/jobs",
    tag = "jobs",
    request_body = JobSubmitRequest,
    responses(
        (status = CREATED, description = "The job was queued.", body = JobResponse),
        (status = NOT_FOUND, description = "The script or the working directory does not exist.",
         body = Problem, content_type = "application/problem+json"),
        (status = UNPROCESSABLE_ENTITY,
         description = "A directive is malformed or the request exceeds the configured resources.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn submit_job(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(request): Json<JobSubmitRequest>,
) -> Result<(StatusCode, Json<JobResponse>), ApiError> {
    let script = PathBuf::from(&request.script_path);
    let overrides = request.overrides;
    let (mut directives, script) = blocking(move || {
        let text = read_script_head(&script)?;
        let directives = parse_text(&text, &overrides)?;
        let resolved = script.canonicalize().unwrap_or(script);
        Ok((directives, resolved))
    })
    .await?
    .map_err(|e: DirectiveError| match e {
        DirectiveError::NotFound(detail) => ApiError::NotFound(detail),
        DirectiveError::Invalid(detail) => ApiError::Unprocessable(detail),
    })?;

    // Names are printed in other users' terminals.
    if let Some(name) = directives
        .name
        .as_deref()
        .filter(|n| n.contains(char::is_control))
    {
        return Err(ApiError::Unprocessable(format!(
            "Job name {} contains a control character.",
            py_repr(name)
        )));
    }
    let resources = get_resources(&state.pool).await?;
    let too_big = |detail: String| Err(ApiError::Unprocessable(detail));
    if directives.cpus < 1 || directives.cpus > resources.total_cpus {
        return too_big(format!(
            "Requested CPU count {} is out of bounds (1\u{2013}{}).",
            directives.cpus, resources.total_cpus
        ));
    }
    let total_gpus = resources.gpu_ids.len();
    if directives.gpus as usize > total_gpus {
        return too_big(format!(
            "Requested GPU count {} is out of bounds (0\u{2013}{total_gpus}).",
            directives.gpus
        ));
    }
    let max_block = max_contiguous_run(resources.gpu_ids.iter().copied());
    if directives.gpus as usize > max_block {
        let mut sorted = resources.gpu_ids.clone();
        sorted.sort_unstable();
        let ids: Vec<String> = sorted.iter().map(u32::to_string).collect();
        return too_big(format!(
            "Requested GPU count {} exceeds the largest block of consecutive GPU IDs ({max_block}) \
             among the managed GPU IDs [{}]. Multi-GPU jobs are placed on consecutive GPU IDs only.",
            directives.gpus,
            ids.join(", ")
        ));
    }
    if directives.mem_mb < 1 || directives.mem_mb > resources.total_mem_mb {
        return too_big(format!(
            "Requested memory {} MB is out of bounds (1\u{2013}{} MB).",
            directives.mem_mb, resources.total_mem_mb
        ));
    }
    // Without a configured maximum, the database's bound applies.
    let max = resources.max_walltime_sec.unwrap_or(DB_INT_MAX);
    match directives.walltime_sec {
        None => directives.walltime_sec = resources.max_walltime_sec,
        Some(asked) if asked > max => {
            return too_big(format!(
                "Requested walltime {asked}s exceeds the maximum allowed {max}s."
            ));
        }
        Some(_) => {}
    }

    let workdir = resolve_workdir(request.workdir, script.clone(), user.name.clone()).await?;
    let name = directives.name.take().or_else(|| petname::petname(2, "-"));
    let new = NewJob {
        id: JobId::generate(),
        username: user.name,
        name,
        script_path: script.to_string_lossy().into_owned(),
        workdir: Some(workdir),
        req_cpus: directives.cpus,
        req_gpus: directives.gpus,
        req_mem_mb: directives.mem_mb,
        walltime_sec: directives.walltime_sec,
        priority: directives.priority,
        log_stdout: None,
        log_stderr: None,
    };
    let row = insert_with_fresh_id(&state.pool, new).await?;
    state.engine.wake();
    Ok((StatusCode::CREATED, Json(job_response(&row))))
}

/// Inserts the job, drawing a new ID when the generated one is already taken.
async fn insert_with_fresh_id(pool: &PgPool, mut job: NewJob) -> Result<JobRow, ApiError> {
    for attempt in 1..=ID_ATTEMPTS {
        match insert_job(pool, &job).await {
            Err(qjob_db::DbError::Sqlx(sqlx::Error::Database(e)))
                if e.is_unique_violation() && attempt < ID_ATTEMPTS =>
            {
                job.id = JobId::generate();
            }
            result => return Ok(result?),
        }
    }
    unreachable!("the last attempt returns")
}

/// The absolute working directory of a job.
///
/// Without `workdir` it is the script's parent. A leading `~` is the submitting user's home
/// (`~name` that of `name`); a path that does not exist is 404, one that is no directory 422.
async fn resolve_workdir(
    workdir: Option<String>,
    script: PathBuf,
    user: String,
) -> Result<String, ApiError> {
    blocking(move || {
        let Some(given) = workdir else {
            let parent = script.parent().unwrap_or_else(|| FsPath::new("/"));
            return Ok(parent.to_string_lossy().into_owned());
        };
        let path = expand_home(&given, &user);
        let Ok(resolved) = path.canonicalize() else {
            return Err(ApiError::NotFound(format!(
                "Working directory not found: {given}"
            )));
        };
        if !resolved.is_dir() {
            return Err(ApiError::Unprocessable(format!(
                "Working directory is not a directory: {given}"
            )));
        }
        Ok(resolved.to_string_lossy().into_owned())
    })
    .await?
}

/// Expands a leading `~` or `~name`; the path is left alone when the user is unknown.
fn expand_home(path: &str, user: &str) -> PathBuf {
    let Some(rest) = path.strip_prefix('~') else {
        return PathBuf::from(path);
    };
    let (name, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let name = if name.is_empty() { user } else { name };
    lookup_user(name).map_or_else(|_| PathBuf::from(path), |u| u.home.join(tail))
}

/// Parses the `state` query: comma-separated, each entry a known status, none repeated.
fn parse_states(value: &str) -> Result<Vec<JobStatus>, ApiError> {
    let parts: Vec<&str> = value.split(',').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(ApiError::BadRequest(
            "state must not contain empty entries.".to_owned(),
        ));
    }
    let mut states = Vec::new();
    for part in parts {
        let state = part.parse::<JobStatus>().map_err(|_| {
            ApiError::BadRequest(format!(
                "Invalid state {}. Valid values: ['queued', 'running', 'cancelling', 'done', \
                 'failed', 'cancelled']",
                py_repr(part)
            ))
        })?;
        if states.contains(&state) {
            return Err(ApiError::BadRequest(
                "states must not contain duplicates.".to_owned(),
            ));
        }
        states.push(state);
    }
    Ok(states)
}

fn parse_sort(value: &str) -> Result<JobSort, ApiError> {
    Ok(match value {
        "submitted" => JobSort::Submitted,
        "started" => JobSort::Started,
        "finished" => JobSort::Finished,
        "priority" => JobSort::Priority,
        "user" => JobSort::User,
        _ => {
            return Err(ApiError::BadRequest(format!(
                "Invalid sort {}. Valid values: ['submitted', 'started', 'finished', 'priority', \
                 'user']",
                py_repr(value)
            )));
        }
    })
}

/// List jobs
///
/// Non-admins see their own jobs, or everyone's with `all_users`. Admins may filter by `user`.
#[utoipa::path(
    get,
    path = "/jobs",
    tag = "jobs",
    params(JobListQuery),
    responses(
        (status = OK, description = "One page of the matching jobs.", body = JobListResponse),
        (status = BAD_REQUEST, description = "The `state` or `sort` value is invalid.",
         body = Problem, content_type = "application/problem+json"),
        (status = UNPROCESSABLE_ENTITY, description = "A query value is malformed or out of range.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<JobListQuery>,
) -> Result<Json<JobListResponse>, ApiError> {
    if !(1..=MAX_JOB_LIST_LIMIT).contains(&query.limit) {
        return Err(ApiError::Unprocessable(format!(
            "limit must be between 1 and {MAX_JOB_LIST_LIMIT}."
        )));
    }
    let offset = i64::try_from(query.offset)
        .map_err(|_| ApiError::Unprocessable("offset is too large.".to_owned()))?;
    let sort = parse_sort(&query.sort)?;
    let states = query.state.as_deref().map(parse_states).transpose()?;
    let filter_user = if user.admin {
        query.user
    } else if query.all_users {
        None
    } else {
        Some(user.name)
    };
    let filter = JobFilter {
        user: filter_user,
        states,
        since: query.since,
        sort,
        limit: i64::from(query.limit),
        offset,
    };
    let (rows, total) = list_jobs(&state.pool, &filter).await?;
    Ok(Json(JobListResponse {
        jobs: rows.iter().map(job_response).collect(),
        total: u64::try_from(total).unwrap_or_default(),
        limit: query.limit,
        offset: query.offset,
    }))
}

/// Looks a job up by its ID text; a malformed ID is just an unknown job.
async fn find(pool: &PgPool, id: &str) -> Result<JobRow, ApiError> {
    let parsed = id.parse::<JobId>().map_err(|_| not_found(id))?;
    get_job(pool, &parsed).await?.ok_or_else(|| not_found(id))
}

/// Get job details
///
/// Any authenticated user may look up any job.
#[utoipa::path(
    get,
    path = "/jobs/{job_id}",
    tag = "jobs",
    params(("job_id" = String, Path, description = "The job's ID.")),
    responses(
        (status = OK, description = "The job.", body = JobResponse),
        (status = NOT_FOUND, description = "No such job.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn get(
    State(state): State<AppState>,
    _user: CurrentUser,
    Path(job_id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    Ok(Json(job_response(&find(&state.pool, &job_id).await?)))
}

/// Cancel a job
///
/// A queued job is cancelled at once; a running one is stopped by the engine and is
/// `cancelling` until it has ended. Only the owner or an admin may cancel.
#[utoipa::path(
    delete,
    path = "/jobs/{job_id}",
    tag = "jobs",
    params(("job_id" = String, Path, description = "The job's ID.")),
    responses(
        (status = OK, description = "The job after the request.", body = JobResponse),
        (status = FORBIDDEN, description = "The job belongs to someone else.",
         body = Problem, content_type = "application/problem+json"),
        (status = NOT_FOUND, description = "No such job.",
         body = Problem, content_type = "application/problem+json"),
        (status = CONFLICT, description = "The job is already cancelling or finished.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn cancel_job(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(job_id): Path<String>,
) -> Result<Json<JobResponse>, ApiError> {
    let id = job_id.parse::<JobId>().map_err(|_| not_found(&job_id))?;
    let mut tx = state.pool.begin().await?;
    let job = lock_job(&mut tx, &id)
        .await?
        .ok_or_else(|| not_found(&job_id))?;
    if !user.admin && job.username != user.name {
        return Err(ApiError::Forbidden(format!(
            "User {} is not allowed to cancel job {} owned by {}.",
            py_repr(&user.name),
            py_repr(&job_id),
            py_repr(&job.username)
        )));
    }
    let queued = job.status == JobStatus::Queued;
    let changed = match job.status {
        JobStatus::Queued => mark_cancelled_queued(&mut tx, &id, Timestamp::now()).await?,
        JobStatus::Running => mark_cancelling(&mut tx, &id).await?,
        _ => false,
    };
    let row = get_job(&mut *tx, &id)
        .await?
        .ok_or_else(|| not_found(&job_id))?;
    if !changed {
        return Err(ApiError::Conflict(format!(
            "Job {} is already in terminal state {}.",
            py_repr(&job_id),
            py_repr(row.status.as_str())
        )));
    }
    tx.commit().await?;
    if queued {
        state.engine.wake();
    } else {
        state.engine.cancel(id);
    }
    Ok(Json(job_response(&row)))
}

/// Get a job's log
///
/// The tail of one log stream, at most `max_bytes` long. Only the owner or an admin may read it.
#[utoipa::path(
    get,
    path = "/jobs/{job_id}/log",
    tag = "jobs",
    params(
        ("job_id" = String, Path, description = "The job's ID."),
        JobLogQuery,
    ),
    responses(
        (status = OK, description = "The log text, or a note that it does not exist yet.",
         body = JobLogResponse),
        (status = BAD_REQUEST, description = "`stream` is neither `stdout` nor `stderr`.",
         body = Problem, content_type = "application/problem+json"),
        (status = FORBIDDEN, description = "The job belongs to someone else, or its log file \
         does not belong to the job's user.",
         body = Problem, content_type = "application/problem+json"),
        (status = NOT_FOUND, description = "No such job, or the log is a link or not a regular file.",
         body = Problem, content_type = "application/problem+json"),
        (status = UNPROCESSABLE_ENTITY, description = "`max_bytes` is out of range.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn get_log(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(job_id): Path<String>,
    Query(query): Query<JobLogQuery>,
) -> Result<Json<JobLogResponse>, ApiError> {
    if !(1..=MAX_LOG_MAX_BYTES).contains(&query.max_bytes) {
        return Err(ApiError::Unprocessable(format!(
            "max_bytes must be between 1 and {MAX_LOG_MAX_BYTES}."
        )));
    }
    let job = find(&state.pool, &job_id).await?;
    if !user.admin && job.username != user.name {
        return Err(ApiError::Forbidden("Access denied.".to_owned()));
    }
    let path = match query.stream.as_str() {
        "stdout" => job.log_stdout.as_deref(),
        "stderr" => job.log_stderr.as_deref(),
        other => {
            return Err(ApiError::BadRequest(format!(
                "stream must be 'stdout' or 'stderr', got {}.",
                py_repr(other)
            )));
        }
    };
    let content = match path {
        None => format!(
            "Log not yet available for job {} (status: {}).",
            py_repr(&job_id),
            job.status.as_str()
        ),
        Some(path) => read_log(path.to_owned(), job.username.clone(), query.max_bytes).await?,
    };
    Ok(Json(JobLogResponse {
        job_id,
        stream: query.stream,
        content,
    }))
}

/// Reads a log, which must belong to the job's user (no account: refused).
///
/// A file that does not exist yet is a note in the content, as in the Python server; a link or
/// other non-regular file is 404, and a file of another owner 403.
async fn read_log(path: String, username: String, max_bytes: u64) -> Result<String, ApiError> {
    blocking(move || {
        let Some(owner) = account_uid(&username)? else {
            tracing::warn!("refusing the log of a job whose user {username:?} has no account");
            return Err(ApiError::Forbidden("Access denied.".to_owned()));
        };
        match read_tail(FsPath::new(&path), owner, max_bytes) {
            Ok(text) => Ok(text),
            Err(LogError::NotFound(shown)) => {
                let absent = matches!(
                    std::fs::symlink_metadata(&path),
                    Err(e) if matches!(
                        e.raw_os_error(),
                        Some(nix::libc::ENOENT | nix::libc::ENOTDIR)
                    )
                );
                if absent {
                    Ok(format!("Log file not found: {shown}"))
                } else {
                    Err(ApiError::NotFound(format!("Log file not found: {shown}")))
                }
            }
            Err(LogError::Forbidden(detail)) => Err(ApiError::Forbidden(detail)),
            Err(LogError::Io(e)) => Err(ApiError::Internal(e.into())),
        }
    })
    .await?
}

/// The API representation of a job row.
fn job_response(row: &JobRow) -> JobResponse {
    JobResponse {
        id: row.id.to_string(),
        user: row.username.clone(),
        name: row.name.clone(),
        status: row.status,
        req_cpus: row.req_cpus,
        req_gpus: row.req_gpus,
        req_mem_mb: row.req_mem_mb,
        priority: row.priority,
        submitted_at: Some(row.submitted_at),
        started_at: row.started_at,
        finished_at: row.finished_at,
        exit_code: row.exit_code,
        log_stdout: row.log_stdout.clone(),
        log_stderr: row.log_stderr.clone(),
        workdir: row.workdir.clone(),
        walltime_sec: row.walltime_sec,
        assigned_cpus: row.assigned_cpus.clone(),
        assigned_gpus: row.assigned_gpus.clone(),
        fail_reason: row.fail_reason,
        peak_mem_mb: row.peak_mem_mb,
        reservation: None,
        wait_reason: None,
    }
}
