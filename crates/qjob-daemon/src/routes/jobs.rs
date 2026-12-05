//! Job submission, listing, lookup, cancellation and log tails.

use std::path::{Path as FsPath, PathBuf};

use axum::extract::State;
use axum::http::StatusCode;
use jiff::Timestamp;
use qjob_api::job::{
    JobListQuery, JobListResponse, JobLogQuery, JobLogResponse, JobResponse, JobSubmitRequest,
    MAX_JOB_LIST_LIMIT, MAX_LOG_MAX_BYTES,
};
use qjob_api::problem::Problem;
use qjob_core::directive::{DirectiveError, Directives, parse_text};
use qjob_core::gpu_blocks::max_contiguous_run;
use qjob_core::job::{JobId, JobStatus};
use qjob_core::reservation::Reservation;
use qjob_core::schedule::{Limits, QueuedJob};
use qjob_core::scope::{reservation_limits, wait_reason};
use qjob_core::units::{DB_INT_MAX, py_repr};
use qjob_db::{
    JobFilter, JobRow, JobSort, NewJob, ReservationRow, get_job, get_resources, insert_job,
    list_jobs, list_reservations, lock_job, mark_cancelled_queued, mark_cancelling,
};
use sqlx::{PgConnection, PgPool};

use super::support::{account_uid, blocking};
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::extract::{Json, Path, Query};
use crate::inspect::{InspectError, Inspection, Inspector, Script, WorkdirFault};
use crate::jobenv::lookup_user;
use crate::logs::{LogError, read_tail};
use crate::reservations::{core_reservations, node_limits};
use crate::state::AppState;

/// Primary-key collisions tolerated before giving up; a fresh ID is drawn each time.
const ID_ATTEMPTS: usize = 3;

/// `detail` of a 404 for `id`, whether it is unknown or not even a valid ID.
fn not_found(id: &str) -> ApiError {
    ApiError::NotFound(format!("Job {} not found.", py_repr(id)))
}

/// Submit a job
///
/// Reads the script on the server as the caller, parses its `#QJOB` lines, applies `overrides`
/// on top and queues the job as the caller. The request must fit the caller's reservation, or
/// for a caller in none, the node.
#[utoipa::path(
    post,
    path = "/jobs",
    tag = "jobs",
    request_body = JobSubmitRequest,
    responses(
        (status = CREATED, description = "The job was queued.", body = JobResponse),
        (status = FORBIDDEN, description = "The caller has no OS account.",
         body = Problem, content_type = "application/problem+json"),
        (status = NOT_FOUND, description = "The script or the working directory does not exist, \
         or the caller may not reach it.",
         body = Problem, content_type = "application/problem+json"),
        (status = UNPROCESSABLE_ENTITY,
         description = "A directive is malformed or the request exceeds the configured resources \
         (for a member of a reservation, the reservation).",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn submit_job(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(request): Json<JobSubmitRequest>,
) -> Result<(StatusCode, Json<JobResponse>), ApiError> {
    let given_workdir = request.workdir;
    let inspection = inspect(
        state.inspector.clone(),
        user.name.clone(),
        PathBuf::from(&request.script_path),
        given_workdir.clone(),
    )
    .await?;
    let Script { head, resolved } = inspection.script.map_err(ApiError::NotFound)?;
    let script = PathBuf::from(resolved);
    let mut directives = parse_text(&head, &request.overrides).map_err(|e| match e {
        DirectiveError::NotFound(detail) => ApiError::NotFound(detail),
        DirectiveError::Invalid(detail) => ApiError::Unprocessable(detail),
    })?;

    if let Some(name) = directives.name.as_deref() {
        refuse_control_characters("Job name", name)?;
    }
    refuse_control_characters("Script path", &script.to_string_lossy())?;
    let scopes = Scopes::read(&mut *state.pool.acquire().await?).await?;
    match scopes.home(&user.name) {
        Some((row, reservation)) => fit_to_limits(
            &mut directives,
            &reservation_limits(&scopes.node, reservation),
            Some(&row.name),
        ),
        None => fit_to_limits(&mut directives, &scopes.node, None),
    }?;

    let workdir = match (inspection.workdir, given_workdir) {
        (Some(Ok(dir)), _) => dir,
        (Some(Err(fault)), Some(given)) => {
            return Err(match fault {
                WorkdirFault::NotFound => {
                    ApiError::NotFound(format!("Working directory not found: {given}"))
                }
                WorkdirFault::NotADirectory => ApiError::Unprocessable(format!(
                    "Working directory is not a directory: {given}"
                )),
            });
        }
        // Without a working directory, the job runs where its script is.
        _ => script
            .parent()
            .unwrap_or_else(|| FsPath::new("/"))
            .to_string_lossy()
            .into_owned(),
    };
    refuse_control_characters("Working directory", &workdir)?;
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
    Ok((StatusCode::CREATED, Json(scopes.response(&row))))
}

/// Looks at the script and the working directory as `user` sees them; `~` in the working
/// directory is the home of `user`.
async fn inspect(
    inspector: Inspector,
    user: String,
    script: PathBuf,
    workdir: Option<String>,
) -> Result<Inspection, ApiError> {
    blocking(move || {
        let workdir = workdir.map(|given| expand_home(&given, &user));
        inspector.inspect(&user, &script, workdir.as_deref())
    })
    .await?
    .map_err(|error| match error {
        InspectError::NoAccount(name) => {
            ApiError::Forbidden(format!("User {} has no OS account.", py_repr(&name)))
        }
        InspectError::Failed(error) => {
            ApiError::Internal(error.context("looking at the submitted files"))
        }
    })
}

/// Refuses a request beyond `limits`, the node's or those of `reservation`, which the message
/// then names; a job without a walltime gets the configured maximum.
fn fit_to_limits(
    directives: &mut Directives,
    limits: &Limits,
    reservation: Option<&str>,
) -> Result<(), ApiError> {
    let within = reservation.map_or_else(String::new, |name| {
        format!(" in reservation {}", py_repr(name))
    });
    let too_big = |detail: String| Err(ApiError::Unprocessable(detail));
    let cpus = limits.cpu_ids.len();
    if directives.cpus < 1 || directives.cpus as usize > cpus {
        return too_big(format!(
            "Requested CPU count {} is out of bounds (1\u{2013}{cpus}){within}.",
            directives.cpus
        ));
    }
    let total_gpus = limits.gpu_ids.len();
    if directives.gpus as usize > total_gpus {
        return too_big(format!(
            "Requested GPU count {} is out of bounds (0\u{2013}{total_gpus}){within}.",
            directives.gpus
        ));
    }
    let max_block = max_contiguous_run(limits.gpu_ids.iter().copied());
    if directives.gpus as usize > max_block {
        let mut sorted = limits.gpu_ids.clone();
        sorted.sort_unstable();
        let ids: Vec<String> = sorted.iter().map(u32::to_string).collect();
        return too_big(format!(
            "Requested GPU count {} exceeds the largest block of consecutive GPU IDs ({max_block}) \
             among the managed GPU IDs [{}]{within}. Multi-GPU jobs are placed on consecutive GPU \
             IDs only.",
            directives.gpus,
            ids.join(", ")
        ));
    }
    if directives.mem_mb < 1 || directives.mem_mb > limits.total_mem_mb {
        return too_big(format!(
            "Requested memory {} MB is out of bounds (1\u{2013}{} MB){within}.",
            directives.mem_mb, limits.total_mem_mb
        ));
    }
    // Without a configured maximum, the database's bound applies.
    let max = limits.max_walltime_sec.unwrap_or(DB_INT_MAX);
    match directives.walltime_sec {
        None => directives.walltime_sec = limits.max_walltime_sec,
        Some(asked) if asked > max => {
            return too_big(format!(
                "Requested walltime {asked}s exceeds the maximum allowed {max}s."
            ));
        }
        Some(_) => {}
    }
    Ok(())
}

/// Refuses `text` with a control character: names and paths are printed in other users'
/// terminals, where an escape sequence or a line break could forge output.
fn refuse_control_characters(what: &str, text: &str) -> Result<(), ApiError> {
    if text.contains(char::is_control) {
        return Err(ApiError::Unprocessable(format!(
            "{what} {} contains a control character.",
            py_repr(text)
        )));
    }
    Ok(())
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
/// The caller's own jobs, the jobs of `user` when one is named, or everyone's with `all_users`.
/// Whose jobs the caller's own are is decided here, from the token.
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
    let filter_user = match query.user {
        Some(named) => Some(named),
        None if query.all_users => None,
        None => Some(user.name),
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
    let scopes = Scopes::read(&mut *state.pool.acquire().await?).await?;
    Ok(Json(JobListResponse {
        jobs: rows.iter().map(|row| scopes.response(row)).collect(),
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
    let job = find(&state.pool, &job_id).await?;
    let scopes = Scopes::read(&mut *state.pool.acquire().await?).await?;
    Ok(Json(scopes.response(&job)))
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
    let scopes = Scopes::read(&mut tx).await?;
    tx.commit().await?;
    if queued {
        state.engine.wake();
    } else {
        state.engine.cancel(id);
    }
    Ok(Json(scopes.response(&row)))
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

/// The node and its reservations, read once per request to check and describe jobs.
struct Scopes {
    node: Limits,
    rows: Vec<ReservationRow>,
    /// `rows` as the core sees them, in the same order.
    reservations: Vec<Reservation>,
}

impl Scopes {
    async fn read(conn: &mut PgConnection) -> Result<Self, ApiError> {
        let resources = get_resources(&mut *conn).await?;
        let rows = list_reservations(&mut *conn).await?;
        Ok(Self {
            node: node_limits(&resources),
            reservations: core_reservations(&rows),
            rows,
        })
    }

    /// The reservation `user` is a member of.
    fn home(&self, user: &str) -> Option<(&ReservationRow, &Reservation)> {
        self.rows
            .iter()
            .zip(&self.reservations)
            .find(|(_, reservation)| reservation.members.contains(user))
    }

    /// The API representation of a job row.
    ///
    /// A queued job belongs to its user's reservation and may say why it waits; any other job
    /// names the reservation that started it, while that exists.
    fn response(&self, row: &JobRow) -> JobResponse {
        let (reservation, wait_reason) = if row.status == JobStatus::Queued {
            let reason = wait_reason(&queued(row), &row.username, &self.node, &self.reservations);
            (
                self.home(&row.username).map(|(home, _)| home.name.clone()),
                reason.map(Into::into),
            )
        } else {
            let started_by = row
                .reservation_id
                .and_then(|id| self.rows.iter().find(|r| r.id == id));
            (started_by.map(|r| r.name.clone()), None)
        };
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
            script_path: Some(row.script_path.clone()),
            reservation,
            wait_reason,
        }
    }
}

/// A queued job as the scheduler sees it.
fn queued(row: &JobRow) -> QueuedJob {
    QueuedJob {
        id: row.id.clone(),
        cpus: row.req_cpus,
        gpus: row.req_gpus,
        mem_mb: row.req_mem_mb,
        walltime_sec: row.walltime_sec,
        priority: row.priority,
        submitted_at: row.submitted_at,
    }
}
