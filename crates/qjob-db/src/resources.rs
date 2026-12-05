//! Queries on the single-row `qjob.resources` table.

use jiff::Timestamp;
use qjob_core::reservation::ReservationMode;
use sqlx::{PgExecutor, Postgres, Transaction};

use crate::DbError;
use crate::convert::{from_db, from_db_opt, from_db_vec, to_db, to_db_vec};

/// The configured resource pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRow {
    /// Number of CPUs available to jobs.
    pub total_cpus: u32,
    /// GPU IDs in the order the administrator entered them.
    pub gpu_ids: Vec<u32>,
    /// Memory available to jobs, in MiB.
    pub total_mem_mb: u32,
    /// Longest walltime a job may request, if limited.
    pub max_walltime_sec: Option<u32>,
    /// Whether memory limits are enforced.
    pub enforce_mem: bool,
    /// Who may create reservations.
    pub reservation_mode: ReservationMode,
    /// Most GPUs a self-service reservation may hold, if limited.
    pub reservation_max_gpus: Option<u32>,
    /// Longest duration of a self-service reservation in seconds, if limited.
    pub reservation_max_sec: Option<u32>,
    /// When the row was last changed.
    pub updated_at: Timestamp,
}

struct RawResources {
    total_cpus: i32,
    gpu_ids: Vec<i32>,
    total_mem_mb: i32,
    max_walltime_sec: Option<i32>,
    enforce_mem: bool,
    reservation_mode: String,
    reservation_max_gpus: Option<i32>,
    reservation_max_sec: Option<i32>,
    updated_at: jiff_sqlx::Timestamp,
}

impl TryFrom<RawResources> for ResourceRow {
    type Error = DbError;

    fn try_from(raw: RawResources) -> Result<Self, DbError> {
        Ok(Self {
            total_cpus: from_db(raw.total_cpus, "total_cpus")?,
            gpu_ids: from_db_vec(raw.gpu_ids, "gpu_ids")?,
            total_mem_mb: from_db(raw.total_mem_mb, "total_mem_mb")?,
            max_walltime_sec: from_db_opt(raw.max_walltime_sec, "max_walltime_sec")?,
            enforce_mem: raw.enforce_mem,
            reservation_mode: raw
                .reservation_mode
                .parse()
                .map_err(|e| DbError::InvalidValue(format!("reservation_mode: {e}")))?,
            reservation_max_gpus: from_db_opt(raw.reservation_max_gpus, "reservation_max_gpus")?,
            reservation_max_sec: from_db_opt(raw.reservation_max_sec, "reservation_max_sec")?,
            updated_at: raw.updated_at.to_jiff(),
        })
    }
}

/// Reads the resource configuration.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is out of range.
pub async fn get_resources<'e>(ex: impl PgExecutor<'e>) -> Result<ResourceRow, DbError> {
    sqlx::query_as!(
        RawResources,
        r#"SELECT total_cpus, gpu_ids, total_mem_mb, max_walltime_sec, enforce_mem,
                  reservation_mode, reservation_max_gpus, reservation_max_sec,
                  updated_at AS "updated_at: jiff_sqlx::Timestamp"
           FROM qjob.resources"#,
    )
    .fetch_one(ex)
    .await?
    .try_into()
}

/// Reads the resource configuration and locks the row until the transaction ends.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is out of range.
pub async fn lock_resources(tx: &mut Transaction<'_, Postgres>) -> Result<ResourceRow, DbError> {
    sqlx::query_as!(
        RawResources,
        r#"SELECT total_cpus, gpu_ids, total_mem_mb, max_walltime_sec, enforce_mem,
                  reservation_mode, reservation_max_gpus, reservation_max_sec,
                  updated_at AS "updated_at: jiff_sqlx::Timestamp"
           FROM qjob.resources FOR UPDATE"#,
    )
    .fetch_one(&mut **tx)
    .await?
    .try_into()
}

/// Replaces the resource configuration and sets `updated_at` to the current time.
///
/// # Errors
///
/// Returns an error if a value does not fit the database or the query fails.
pub async fn update_resources(
    tx: &mut Transaction<'_, Postgres>,
    row: &ResourceRow,
) -> Result<(), DbError> {
    let total_cpus = to_db(row.total_cpus, "total_cpus")?;
    let gpu_ids = to_db_vec(&row.gpu_ids, "gpu_ids")?;
    let total_mem_mb = to_db(row.total_mem_mb, "total_mem_mb")?;
    let max_walltime_sec = row
        .max_walltime_sec
        .map(|v| to_db(v, "max_walltime_sec"))
        .transpose()?;
    let max_gpus = row
        .reservation_max_gpus
        .map(|v| to_db(v, "reservation_max_gpus"))
        .transpose()?;
    let max_sec = row
        .reservation_max_sec
        .map(|v| to_db(v, "reservation_max_sec"))
        .transpose()?;
    sqlx::query!(
        "UPDATE qjob.resources SET total_cpus = $1, gpu_ids = $2, total_mem_mb = $3, \
         max_walltime_sec = $4, enforce_mem = $5, reservation_mode = $6, \
         reservation_max_gpus = $7, reservation_max_sec = $8, updated_at = now()",
        total_cpus,
        &gpu_ids,
        total_mem_mb,
        max_walltime_sec,
        row.enforce_mem,
        row.reservation_mode.as_str(),
        max_gpus,
        max_sec,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}
