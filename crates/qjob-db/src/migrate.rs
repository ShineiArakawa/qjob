//! Schema migrations and status checks.

use std::borrow::Cow;
use std::sync::LazyLock;

use sqlx::PgPool;
use sqlx::migrate::Migrator;

use crate::DbError;

const MIGRATIONS_TABLE: &str = "qjob._sqlx_migrations";

/// The embedded migrations, tracked in `qjob._sqlx_migrations`.
///
/// The table is schema-qualified because an unqualified name follows `search_path`,
/// where a `$user` schema named `qjob` appears only after the first migration.
static MIGRATOR: LazyLock<Migrator> = LazyLock::new(|| {
    let mut migrator = sqlx::migrate!("./migrations");
    migrator.table_name = Cow::Borrowed(MIGRATIONS_TABLE);
    migrator.create_schemas = Cow::Owned(vec![Cow::Borrowed("qjob")]);
    migrator
});

/// How the database schema compares with the migrations embedded in this binary.
#[derive(Debug, PartialEq, Eq)]
pub enum SchemaStatus {
    /// Every embedded migration is applied.
    Current,
    /// Descriptions of the migrations not yet applied.
    Pending(Vec<String>),
    /// A version this binary does not embed is applied.
    Unknown,
}

/// Compares the applied migrations with the embedded ones.
///
/// # Errors
///
/// Returns an error if the database cannot be queried.
pub async fn schema_status(pool: &PgPool) -> Result<SchemaStatus, DbError> {
    let table: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('qjob._sqlx_migrations')::text")
            .fetch_one(pool)
            .await?;
    let applied: Vec<i64> = if table.is_some() {
        sqlx::query_scalar("SELECT version FROM qjob._sqlx_migrations WHERE success")
            .fetch_all(pool)
            .await?
    } else {
        Vec::new()
    };
    let known = |v: i64| MIGRATOR.iter().any(|m| m.version == v);
    if applied.iter().any(|&v| !known(v)) {
        return Ok(SchemaStatus::Unknown);
    }
    let pending: Vec<String> = MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration() && !applied.contains(&m.version))
        .map(|m| m.description.to_string())
        .collect();
    Ok(if pending.is_empty() {
        SchemaStatus::Current
    } else {
        SchemaStatus::Pending(pending)
    })
}

/// Applies all pending migrations.
///
/// # Errors
///
/// Returns an error if a migration fails.
pub async fn migrate(pool: &PgPool) -> Result<(), DbError> {
    MIGRATOR.run(pool).await?;
    Ok(())
}

/// Whether the `qjob` schema exists or the current user may create it.
///
/// # Errors
///
/// Returns an error if the database cannot be queried.
pub async fn can_create_schema(pool: &PgPool) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'qjob') \
         OR has_database_privilege(current_database(), 'CREATE')",
    )
    .fetch_one(pool)
    .await?)
}

/// Whether tables of the Python version remain in `public`.
///
/// # Errors
///
/// Returns an error if the database cannot be queried.
pub async fn legacy_tables_present(pool: &PgPool) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_tables WHERE schemaname = 'public' \
         AND tablename IN ('jobs', 'resources', 'api_tokens'))",
    )
    .fetch_one(pool)
    .await?)
}
