//! Database pool, migrations and queries.

mod lock;
mod migrate;
mod pool;
mod url;

pub use lock::SchedulerLock;
pub use migrate::{SchemaStatus, can_create_schema, legacy_tables_present, migrate, schema_status};
pub use pool::connect;
pub use url::{describe_target, normalize_url};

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
}
