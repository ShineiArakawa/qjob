//! Queries on `qjob.reservations` and `qjob.reservation_members`.

use jiff::Timestamp;
use sqlx::{PgExecutor, Postgres, Transaction};

use crate::DbError;
use crate::convert::{from_db, from_db_opt, from_db_vec, to_db, to_db_vec};

/// A reservation as stored in the database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservationRow {
    /// Reservation identifier.
    pub id: i64,
    /// Unique name.
    pub name: String,
    /// User who created the reservation.
    pub owner: String,
    /// Users who may run jobs in it, ascending.
    pub members: Vec<String>,
    /// GPU IDs it holds, ascending.
    pub gpu_ids: Vec<u32>,
    /// CPU IDs it holds, ascending.
    pub cpu_ids: Vec<u32>,
    /// Memory it holds, in MiB.
    pub mem_mb: u32,
    /// Whether it holds its resources now; otherwise it waits for them.
    pub active: bool,
    /// Duration of a waiting `--for` reservation, in seconds.
    pub duration_sec: Option<u32>,
    /// When it ends; `None` for no expiry or while waiting.
    pub expires_at: Option<Timestamp>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it became active.
    pub activated_at: Option<Timestamp>,
}

/// The fields supplied when creating a reservation.
#[derive(Clone, Debug)]
pub struct NewReservation {
    /// Unique name.
    pub name: String,
    /// User who creates the reservation.
    pub owner: String,
    /// Users who may run jobs in it.
    pub members: Vec<String>,
    /// GPU IDs to hold.
    pub gpu_ids: Vec<u32>,
    /// CPU IDs to hold.
    pub cpu_ids: Vec<u32>,
    /// Memory to hold, in MiB.
    pub mem_mb: u32,
    /// Whether it starts active.
    pub active: bool,
    /// Duration of a waiting `--for` reservation, in seconds.
    pub duration_sec: Option<u32>,
    /// When it ends, if it is active and limited.
    pub expires_at: Option<Timestamp>,
}

struct RawReservation {
    id: i64,
    name: String,
    owner: String,
    members: Vec<String>,
    gpu_ids: Vec<i32>,
    cpu_ids: Vec<i32>,
    mem_mb: i32,
    status: String,
    duration_sec: Option<i32>,
    expires_at: Option<jiff_sqlx::Timestamp>,
    created_at: jiff_sqlx::Timestamp,
    activated_at: Option<jiff_sqlx::Timestamp>,
}

impl TryFrom<RawReservation> for ReservationRow {
    type Error = DbError;

    fn try_from(raw: RawReservation) -> Result<Self, DbError> {
        let active = match raw.status.as_str() {
            "active" => true,
            "pending" => false,
            other => {
                return Err(DbError::InvalidValue(format!(
                    "reservation status: {other}"
                )));
            }
        };
        let mut gpu_ids = from_db_vec(raw.gpu_ids, "gpu_ids")?;
        gpu_ids.sort_unstable();
        let mut cpu_ids = from_db_vec(raw.cpu_ids, "cpu_ids")?;
        cpu_ids.sort_unstable();
        Ok(Self {
            id: raw.id,
            name: raw.name,
            owner: raw.owner,
            members: raw.members,
            gpu_ids,
            cpu_ids,
            mem_mb: from_db(raw.mem_mb, "mem_mb")?,
            active,
            duration_sec: from_db_opt(raw.duration_sec, "duration_sec")?,
            expires_at: raw.expires_at.map(jiff_sqlx::Timestamp::to_jiff),
            created_at: raw.created_at.to_jiff(),
            activated_at: raw.activated_at.map(jiff_sqlx::Timestamp::to_jiff),
        })
    }
}

fn wrap(ts: Timestamp) -> jiff_sqlx::Timestamp {
    jiff_sqlx::Timestamp::from(ts)
}

/// Converts IDs for storage, ascending.
fn to_db_sorted(ids: &[u32], what: &'static str) -> Result<Vec<i32>, DbError> {
    let mut ids = to_db_vec(ids, what)?;
    ids.sort_unstable();
    Ok(ids)
}

fn status(active: bool) -> &'static str {
    if active { "active" } else { "pending" }
}

/// Lists all reservations, oldest first.
///
/// # Errors
///
/// Returns an error if the query fails or a stored value is invalid.
pub async fn list_reservations<'e>(
    ex: impl PgExecutor<'e>,
) -> Result<Vec<ReservationRow>, DbError> {
    sqlx::query_as!(
        RawReservation,
        r#"SELECT r.id, r.name, r.owner,
               COALESCE((SELECT array_agg(m.username ORDER BY m.username)
                         FROM qjob.reservation_members m WHERE m.reservation_id = r.id),
                        '{}') AS "members!",
               r.gpu_ids, r.cpu_ids, r.mem_mb, r.status, r.duration_sec,
               r.expires_at AS "expires_at?: jiff_sqlx::Timestamp",
               r.created_at AS "created_at: jiff_sqlx::Timestamp",
               r.activated_at AS "activated_at?: jiff_sqlx::Timestamp"
           FROM qjob.reservations r ORDER BY r.created_at, r.id"#,
    )
    .fetch_all(ex)
    .await?
    .into_iter()
    .map(ReservationRow::try_from)
    .collect()
}

async fn fetch(tx: &mut Transaction<'_, Postgres>, id: i64) -> Result<ReservationRow, DbError> {
    sqlx::query_as!(
        RawReservation,
        r#"SELECT r.id, r.name, r.owner,
               COALESCE((SELECT array_agg(m.username ORDER BY m.username)
                         FROM qjob.reservation_members m WHERE m.reservation_id = r.id),
                        '{}') AS "members!",
               r.gpu_ids, r.cpu_ids, r.mem_mb, r.status, r.duration_sec,
               r.expires_at AS "expires_at?: jiff_sqlx::Timestamp",
               r.created_at AS "created_at: jiff_sqlx::Timestamp",
               r.activated_at AS "activated_at?: jiff_sqlx::Timestamp"
           FROM qjob.reservations r WHERE r.id = $1"#,
        id,
    )
    .fetch_one(&mut **tx)
    .await?
    .try_into()
}

async fn replace_members(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    members: &[String],
) -> Result<(), DbError> {
    sqlx::query!(
        "DELETE FROM qjob.reservation_members WHERE reservation_id = $1",
        id
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query!(
        "INSERT INTO qjob.reservation_members (username, reservation_id)
         SELECT username, $1 FROM unnest($2::text[]) AS username",
        id,
        members,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Inserts a reservation with its members and returns it as stored.
///
/// An active reservation gets `activated_at = now`.
///
/// # Errors
///
/// Returns an error if a value does not fit the database, a constraint fails
/// (duplicate name, a user already in another reservation) or the query fails.
pub async fn insert_reservation(
    tx: &mut Transaction<'_, Postgres>,
    new: &NewReservation,
    now: Timestamp,
) -> Result<ReservationRow, DbError> {
    let gpu_ids = to_db_sorted(&new.gpu_ids, "gpu_ids")?;
    let cpu_ids = to_db_sorted(&new.cpu_ids, "cpu_ids")?;
    let mem_mb = to_db(new.mem_mb, "mem_mb")?;
    let duration_sec = new
        .duration_sec
        .map(|v| to_db(v, "duration_sec"))
        .transpose()?;
    let id = sqlx::query_scalar!(
        "INSERT INTO qjob.reservations (name, owner, gpu_ids, cpu_ids, mem_mb, status,
                                        duration_sec, expires_at, created_at, activated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING id",
        new.name,
        new.owner,
        &gpu_ids,
        &cpu_ids,
        mem_mb,
        status(new.active),
        duration_sec,
        new.expires_at.map(wrap) as _,
        wrap(now) as _,
        new.active.then(|| wrap(now)) as _,
    )
    .fetch_one(&mut **tx)
    .await?;
    replace_members(tx, id, &new.members).await?;
    fetch(tx, id).await
}

/// Writes everything but the name, owner and creation time, and replaces the members.
///
/// # Errors
///
/// Returns an error if a value does not fit the database, a constraint fails
/// or the query fails.
pub async fn update_reservation(
    tx: &mut Transaction<'_, Postgres>,
    row: &ReservationRow,
) -> Result<(), DbError> {
    let gpu_ids = to_db_sorted(&row.gpu_ids, "gpu_ids")?;
    let cpu_ids = to_db_sorted(&row.cpu_ids, "cpu_ids")?;
    let mem_mb = to_db(row.mem_mb, "mem_mb")?;
    let duration_sec = row
        .duration_sec
        .map(|v| to_db(v, "duration_sec"))
        .transpose()?;
    sqlx::query!(
        "UPDATE qjob.reservations
         SET gpu_ids = $2, cpu_ids = $3, mem_mb = $4, status = $5, duration_sec = $6,
             expires_at = $7, activated_at = $8
         WHERE id = $1",
        row.id,
        &gpu_ids,
        &cpu_ids,
        mem_mb,
        status(row.active),
        duration_sec,
        row.expires_at.map(wrap) as _,
        row.activated_at.map(wrap) as _,
    )
    .execute(&mut **tx)
    .await?;
    replace_members(tx, row.id, &row.members).await
}

/// Deletes a reservation; returns whether it existed.
///
/// Its members are removed and the jobs started in it fall back to the shared pool.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn delete_reservation(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
) -> Result<bool, DbError> {
    let result = sqlx::query!("DELETE FROM qjob.reservations WHERE id = $1", id)
        .execute(&mut **tx)
        .await?;
    Ok(result.rows_affected() == 1)
}
