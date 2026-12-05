//! Database pool, migrations and queries.

mod convert;
mod jobs;
mod lock;
mod migrate;
mod pool;
mod reservations;
mod resources;
mod tokens;
mod url;

pub use jobs::{
    Finalization, JobCounts, JobFilter, JobRow, JobSort, NewJob, active_jobs, count_jobs,
    finalize_job, get_job, insert_job, list_jobs, lock_job, mark_cancelled_queued, mark_cancelling,
    mark_running, queued_jobs, requeue_job, set_log_paths,
};
pub use lock::SchedulerLock;
pub use migrate::{SchemaStatus, can_create_schema, legacy_tables_present, migrate, schema_status};
pub use pool::connect;
pub use reservations::{
    NewReservation, ReservationRow, delete_reservation, insert_reservation, list_reservations,
    update_reservation,
};
pub use resources::{ResourceRow, get_resources, lock_resources, update_resources};
pub use tokens::{insert_token, user_for_token_hash};
pub use url::describe_target;

/// Advisory lock key held by the running scheduler.
pub const ADVISORY_LOCK_KEY: i64 = 0x716A_6F62;

/// Errors raised by the database layer.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// A query or connection failed.
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    /// Applying or inspecting migrations failed.
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// The URL could not be parsed. The message never contains the URL.
    #[error("{0}")]
    InvalidUrl(String),
    /// An integer does not fit between the database and Rust types.
    #[error("value out of range: {0}")]
    OutOfRange(&'static str),
    /// A stored value is not one the program knows.
    #[error("invalid stored value: {0}")]
    InvalidValue(String),
}
