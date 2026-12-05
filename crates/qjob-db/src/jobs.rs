//! Queries on `qjob.jobs`.

use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use sqlx::{PgExecutor, Postgres, Transaction};

use crate::DbError;
use crate::convert::{from_db, from_db_opt, from_db_u8, from_db_vec, to_db, to_db_u8, to_db_vec};

/// A job as stored in the database.
#[derive(Clone, Debug)]
pub struct JobRow {
    /// Job identifier.
    pub id: JobId,
    /// Submitting user.
    pub username: String,
    /// Optional display name.
    pub name: Option<String>,
    /// Path of the job script.
    pub script_path: String,
    /// Working directory, if one was given.
    pub workdir: Option<String>,
    /// Lifecycle state.
    pub status: JobStatus,
    /// Why the job failed, for failed jobs.
    pub fail_reason: Option<FailReason>,
    /// Requested CPUs.
    pub req_cpus: u32,
    /// Requested GPUs.
    pub req_gpus: u32,
    /// Requested memory in MiB.
    pub req_mem_mb: u32,
    /// Requested walltime in seconds.
    pub walltime_sec: Option<u32>,
    /// Priority from 0 to 100.
    pub priority: u8,
    /// When the job was submitted.
    pub submitted_at: Timestamp,
    /// When the job started running.
    pub started_at: Option<Timestamp>,
    /// When the job reached a terminal state.
    pub finished_at: Option<Timestamp>,
    /// Exit code of the job process.
    pub exit_code: Option<i32>,
    /// CPUs assigned at start, kept after the job ends.
    pub assigned_cpus: Vec<u32>,
    /// GPUs assigned at start, kept after the job ends.
    pub assigned_gpus: Vec<u32>,
    /// Peak memory use in MiB, if measured.
    pub peak_mem_mb: Option<u32>,
    /// Path of the standard output log.
    pub log_stdout: Option<String>,
    /// Path of the standard error log.
    pub log_stderr: Option<String>,
    /// The reservation the job was started in; `None` for the shared pool.
    pub reservation_id: Option<i64>,
}

/// The fields a client supplies when submitting a job.
#[derive(Clone, Debug)]
pub struct NewJob {
    /// Job identifier.
    pub id: JobId,
    /// Submitting user.
    pub username: String,
    /// Optional display name.
    pub name: Option<String>,
    /// Path of the job script.
    pub script_path: String,
    /// Working directory.
    pub workdir: Option<String>,
    /// Requested CPUs.
    pub req_cpus: u32,
    /// Requested GPUs.
    pub req_gpus: u32,
    /// Requested memory in MiB.
    pub req_mem_mb: u32,
    /// Requested walltime in seconds.
    pub walltime_sec: Option<u32>,
    /// Priority from 0 to 100.
    pub priority: u8,
    /// Path of the standard output log.
    pub log_stdout: Option<String>,
    /// Path of the standard error log.
    pub log_stderr: Option<String>,
}

/// Sort order of a job listing; ties fall back to the newest submission.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobSort {
    /// Newest submission first.
    Submitted,
    /// Latest start first; jobs that never started last.
    Started,
    /// Latest finish first; unfinished jobs last.
    Finished,
    /// Highest priority first.
    Priority,
    /// Username ascending.
    User,
}

/// Filters, order and page of a job listing.
#[derive(Clone, Debug)]
pub struct JobFilter {
    /// Only this user's jobs; all users when `None`.
    pub user: Option<String>,
    /// Only jobs in one of these states.
    pub states: Option<Vec<JobStatus>>,
    /// Only jobs submitted at or after this time.
    pub since: Option<Timestamp>,
    /// Sort order.
    pub sort: JobSort,
    /// Maximum number of rows.
    pub limit: i64,
    /// Number of rows to skip.
    pub offset: i64,
}

/// The outcome recorded when a job ends.
#[derive(Clone, Debug)]
pub struct Finalization {
    /// Terminal state.
    pub status: JobStatus,
    /// Why the job failed.
    pub fail_reason: Option<FailReason>,
    /// Exit code of the job process.
    pub exit_code: Option<i32>,
    /// When the job ended.
    pub finished_at: Timestamp,
    /// Peak memory use in MiB.
    pub peak_mem_mb: Option<u32>,
}

struct RawJob {
    id: String,
    username: String,
    name: Option<String>,
    script_path: String,
    workdir: Option<String>,
    status: String,
    fail_reason: Option<String>,
    req_cpus: i32,
    req_gpus: i32,
    req_mem_mb: i32,
    walltime_sec: Option<i32>,
    priority: i32,
    submitted_at: jiff_sqlx::Timestamp,
    started_at: Option<jiff_sqlx::Timestamp>,
    finished_at: Option<jiff_sqlx::Timestamp>,
    exit_code: Option<i32>,
    assigned_cpus: Vec<i32>,
    assigned_gpus: Vec<i32>,
    peak_mem_mb: Option<i32>,
    log_stdout: Option<String>,
    log_stderr: Option<String>,
    reservation_id: Option<i64>,
}

fn invalid<E: std::fmt::Display>(what: &str, err: E) -> DbError {
    DbError::InvalidValue(format!("{what}: {err}"))
}

impl TryFrom<RawJob> for JobRow {
    type Error = DbError;

    fn try_from(raw: RawJob) -> Result<Self, DbError> {
        Ok(Self {
            id: raw.id.parse().map_err(|e| invalid("id", e))?,
            username: raw.username,
            name: raw.name,
            script_path: raw.script_path,
            workdir: raw.workdir,
            status: raw.status.parse().map_err(|e| invalid("status", e))?,
            fail_reason: raw
                .fail_reason
                .map(|r| r.parse().map_err(|e| invalid("fail_reason", e)))
                .transpose()?,
            req_cpus: from_db(raw.req_cpus, "req_cpus")?,
            req_gpus: from_db(raw.req_gpus, "req_gpus")?,
            req_mem_mb: from_db(raw.req_mem_mb, "req_mem_mb")?,
            walltime_sec: from_db_opt(raw.walltime_sec, "walltime_sec")?,
            priority: from_db_u8(raw.priority, "priority")?,
            submitted_at: raw.submitted_at.to_jiff(),
            started_at: raw.started_at.map(jiff_sqlx::Timestamp::to_jiff),
            finished_at: raw.finished_at.map(jiff_sqlx::Timestamp::to_jiff),
            exit_code: raw.exit_code,
            assigned_cpus: from_db_vec(raw.assigned_cpus, "assigned_cpus")?,
            assigned_gpus: from_db_vec(raw.assigned_gpus, "assigned_gpus")?,
            peak_mem_mb: from_db_opt(raw.peak_mem_mb, "peak_mem_mb")?,
            log_stdout: raw.log_stdout,
            log_stderr: raw.log_stderr,
            reservation_id: raw.reservation_id,
        })
    }
}

fn rows(raw: Vec<RawJob>) -> Result<Vec<JobRow>, DbError> {
    raw.into_iter().map(JobRow::try_from).collect()
}

fn wrap(ts: Timestamp) -> jiff_sqlx::Timestamp {
    jiff_sqlx::Timestamp::from(ts)
}

/// Runs one statement of the job listing and decodes the rows.
///
/// `sqlx` needs each statement as a literal, so the column list is repeated
/// in every job query; the offline metadata check keeps them honest.
macro_rules! list_page {
    ($sql:literal, $ex:expr, $user:expr, $states:expr, $since:expr, $limit:expr, $offset:expr) => {
        sqlx::query_as!(RawJob, $sql, $user, $states, $since as _, $limit, $offset)
            .fetch_all($ex)
            .await?
    };
}

/// Inserts a queued job and returns it as stored.
///
/// # Errors
///
/// Returns an error if a value does not fit the database or the query fails.
pub async fn insert_job<'e>(ex: impl PgExecutor<'e>, job: &NewJob) -> Result<JobRow, DbError> {
    let cpus = to_db(job.req_cpus, "req_cpus")?;
    let gpus = to_db(job.req_gpus, "req_gpus")?;
    let mem_mb = to_db(job.req_mem_mb, "req_mem_mb")?;
    let walltime_sec = job
        .walltime_sec
        .map(|v| to_db(v, "walltime_sec"))
        .transpose()?;
    sqlx::query_as!(
        RawJob,
        r#"INSERT INTO qjob.jobs (id, username, name, script_path, workdir, req_cpus, req_gpus,
                                  req_mem_mb, walltime_sec, priority, log_stdout, log_stderr)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
           RETURNING id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id"#,
        job.id.as_str(),
        job.username,
        job.name,
        job.script_path,
        job.workdir,
        cpus,
        gpus,
        mem_mb,
        walltime_sec,
        to_db_u8(job.priority),
        job.log_stdout,
        job.log_stderr,
    )
    .fetch_one(ex)
    .await?
    .try_into()
}

/// Fetches a job by ID.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is invalid.
pub async fn get_job<'e>(ex: impl PgExecutor<'e>, id: &JobId) -> Result<Option<JobRow>, DbError> {
    sqlx::query_as!(
        RawJob,
        r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs WHERE id = $1"#,
        id.as_str()
    )
    .fetch_optional(ex)
    .await?
    .map(JobRow::try_from)
    .transpose()
}

/// Fetches a job by ID and locks its row until the transaction ends.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is invalid.
pub async fn lock_job(
    tx: &mut Transaction<'_, Postgres>,
    id: &JobId,
) -> Result<Option<JobRow>, DbError> {
    sqlx::query_as!(
        RawJob,
        r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs WHERE id = $1 FOR UPDATE"#,
        id.as_str()
    )
    .fetch_optional(&mut **tx)
    .await?
    .map(JobRow::try_from)
    .transpose()
}

/// Lists one page of jobs and the number of jobs matching the filters.
///
/// The total ignores `limit` and `offset`. Each sort order is its own static
/// statement, so no SQL text is built at run time.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is invalid.
#[allow(clippy::too_many_lines)] // five static statements, one per sort order
pub async fn list_jobs<'e, E>(ex: E, filter: &JobFilter) -> Result<(Vec<JobRow>, i64), DbError>
where
    E: PgExecutor<'e> + Copy,
{
    let user = filter.user.as_deref();
    let states: Option<Vec<String>> = filter
        .states
        .as_ref()
        .map(|s| s.iter().map(|s| s.as_str().to_owned()).collect());
    let states = states.as_deref();
    let since = filter.since.map(wrap);
    let (limit, offset) = (filter.limit, filter.offset);
    let raw = match filter.sort {
        JobSort::Submitted => list_page!(
            r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs
               WHERE ($1::text IS NULL OR username = $1)
                 AND ($2::text[] IS NULL OR status = ANY($2))
                 AND ($3::timestamptz IS NULL OR submitted_at >= $3)
               ORDER BY submitted_at DESC LIMIT $4 OFFSET $5"#,
            ex,
            user,
            states,
            since,
            limit,
            offset
        ),
        JobSort::Started => list_page!(
            r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs
               WHERE ($1::text IS NULL OR username = $1)
                 AND ($2::text[] IS NULL OR status = ANY($2))
                 AND ($3::timestamptz IS NULL OR submitted_at >= $3)
               ORDER BY started_at DESC NULLS LAST, submitted_at DESC LIMIT $4 OFFSET $5"#,
            ex,
            user,
            states,
            since,
            limit,
            offset
        ),
        JobSort::Finished => list_page!(
            r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs
               WHERE ($1::text IS NULL OR username = $1)
                 AND ($2::text[] IS NULL OR status = ANY($2))
                 AND ($3::timestamptz IS NULL OR submitted_at >= $3)
               ORDER BY finished_at DESC NULLS LAST, submitted_at DESC LIMIT $4 OFFSET $5"#,
            ex,
            user,
            states,
            since,
            limit,
            offset
        ),
        JobSort::Priority => list_page!(
            r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs
               WHERE ($1::text IS NULL OR username = $1)
                 AND ($2::text[] IS NULL OR status = ANY($2))
                 AND ($3::timestamptz IS NULL OR submitted_at >= $3)
               ORDER BY priority DESC, submitted_at DESC LIMIT $4 OFFSET $5"#,
            ex,
            user,
            states,
            since,
            limit,
            offset
        ),
        JobSort::User => list_page!(
            r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs
               WHERE ($1::text IS NULL OR username = $1)
                 AND ($2::text[] IS NULL OR status = ANY($2))
                 AND ($3::timestamptz IS NULL OR submitted_at >= $3)
               ORDER BY username ASC, submitted_at DESC LIMIT $4 OFFSET $5"#,
            ex,
            user,
            states,
            since,
            limit,
            offset
        ),
    };
    let total = sqlx::query_scalar!(
        r#"SELECT count(*) AS "total!" FROM qjob.jobs
           WHERE ($1::text IS NULL OR username = $1)
             AND ($2::text[] IS NULL OR status = ANY($2))
             AND ($3::timestamptz IS NULL OR submitted_at >= $3)"#,
        user,
        states,
        since as _,
    )
    .fetch_one(ex)
    .await?;
    Ok((rows(raw)?, total))
}

/// Numbers of unfinished jobs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JobCounts {
    /// Running and cancelling jobs.
    pub active: u64,
    /// Queued jobs.
    pub queued: u64,
}

/// Counts the running, cancelling and queued jobs without reading them.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn count_jobs<'e>(ex: impl PgExecutor<'e>) -> Result<JobCounts, DbError> {
    let counts = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE status IN ('running', 'cancelling')) AS "active!",
                  count(*) FILTER (WHERE status = 'queued') AS "queued!"
           FROM qjob.jobs WHERE status IN ('queued', 'running', 'cancelling')"#
    )
    .fetch_one(ex)
    .await?;
    let count = |n: i64| u64::try_from(n).map_err(|_| DbError::OutOfRange("job count"));
    Ok(JobCounts {
        active: count(counts.active)?,
        queued: count(counts.queued)?,
    })
}

/// Lists queued jobs, oldest submission first.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is invalid.
pub async fn queued_jobs<'e>(ex: impl PgExecutor<'e>) -> Result<Vec<JobRow>, DbError> {
    rows(
        sqlx::query_as!(
            RawJob,
            r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs WHERE status = 'queued' ORDER BY submitted_at, id"#
        )
        .fetch_all(ex)
        .await?,
    )
}

/// Lists running and cancelling jobs.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is invalid.
pub async fn active_jobs<'e>(ex: impl PgExecutor<'e>) -> Result<Vec<JobRow>, DbError> {
    rows(
        sqlx::query_as!(
            RawJob,
            r#"SELECT id, username, name, script_path, workdir, status, fail_reason,
               req_cpus, req_gpus, req_mem_mb, walltime_sec, priority,
               submitted_at AS "submitted_at: jiff_sqlx::Timestamp",
               started_at AS "started_at?: jiff_sqlx::Timestamp",
               finished_at AS "finished_at?: jiff_sqlx::Timestamp",
               exit_code, assigned_cpus, assigned_gpus, peak_mem_mb, log_stdout, log_stderr,
               reservation_id
               FROM qjob.jobs WHERE status IN ('running', 'cancelling') ORDER BY submitted_at, id"#
        )
        .fetch_all(ex)
        .await?,
    )
}

/// Moves a queued job to running with its assignment and reservation; returns whether it changed.
///
/// # Errors
///
/// Returns an error if a value does not fit the database or the query fails.
pub async fn mark_running(
    tx: &mut Transaction<'_, Postgres>,
    id: &JobId,
    cpus: &[u32],
    gpus: &[u32],
    started_at: Timestamp,
    reservation_id: Option<i64>,
) -> Result<bool, DbError> {
    let cpus = to_db_vec(cpus, "assigned_cpus")?;
    let gpus = to_db_vec(gpus, "assigned_gpus")?;
    let result = sqlx::query!(
        "UPDATE qjob.jobs SET status = 'running', assigned_cpus = $2, assigned_gpus = $3,
                              started_at = $4, reservation_id = $5
         WHERE id = $1 AND status = 'queued'",
        id.as_str(),
        &cpus,
        &gpus,
        wrap(started_at) as _,
        reservation_id,
    )
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Records the files a starting job writes its stdout and stderr to.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn set_log_paths<'e>(
    ex: impl PgExecutor<'e>,
    id: &JobId,
    stdout: &str,
    stderr: &str,
) -> Result<(), DbError> {
    sqlx::query!(
        "UPDATE qjob.jobs SET log_stdout = $2, log_stderr = $3 WHERE id = $1",
        id.as_str(),
        stdout,
        stderr,
    )
    .execute(ex)
    .await?;
    Ok(())
}

/// Returns a running job whose supervisor never started to the queue; returns whether it changed.
///
/// Undoes [`mark_running`] and puts back the log paths the job had before [`set_log_paths`].
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn requeue_job<'e>(
    ex: impl PgExecutor<'e>,
    id: &JobId,
    log_stdout: Option<&str>,
    log_stderr: Option<&str>,
) -> Result<bool, DbError> {
    let result = sqlx::query!(
        "UPDATE qjob.jobs SET status = 'queued', assigned_cpus = '{}', assigned_gpus = '{}',
                              started_at = NULL, reservation_id = NULL,
                              log_stdout = $2, log_stderr = $3
         WHERE id = $1 AND status = 'running'",
        id.as_str(),
        log_stdout,
        log_stderr,
    )
    .execute(ex)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Moves a running job to cancelling; returns whether it changed.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn mark_cancelling(
    tx: &mut Transaction<'_, Postgres>,
    id: &JobId,
) -> Result<bool, DbError> {
    let result = sqlx::query!(
        "UPDATE qjob.jobs SET status = 'cancelling' WHERE id = $1 AND status = 'running'",
        id.as_str(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Cancels a queued job and stamps `finished_at`; returns whether it changed.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn mark_cancelled_queued(
    tx: &mut Transaction<'_, Postgres>,
    id: &JobId,
    now: Timestamp,
) -> Result<bool, DbError> {
    let result = sqlx::query!(
        "UPDATE qjob.jobs SET status = 'cancelled', finished_at = $2
         WHERE id = $1 AND status = 'queued'",
        id.as_str(),
        wrap(now) as _,
    )
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Records the outcome of a running or cancelling job; returns whether it changed.
///
/// Assignment and start time are left as they were.
///
/// # Errors
///
/// Returns an error if a value does not fit the database or the query fails.
pub async fn finalize_job<'e>(
    ex: impl PgExecutor<'e>,
    id: &JobId,
    fin: &Finalization,
) -> Result<bool, DbError> {
    let peak_mem_mb = fin
        .peak_mem_mb
        .map(|v| to_db(v, "peak_mem_mb"))
        .transpose()?;
    let result = sqlx::query!(
        "UPDATE qjob.jobs SET status = $2, fail_reason = $3, exit_code = $4, finished_at = $5,
                              peak_mem_mb = $6
         WHERE id = $1 AND status IN ('running', 'cancelling')",
        id.as_str(),
        fin.status.as_str(),
        fin.fail_reason.map(FailReason::as_str),
        fin.exit_code,
        wrap(fin.finished_at) as _,
        peak_mem_mb,
    )
    .execute(ex)
    .await?;
    Ok(result.rows_affected() == 1)
}
