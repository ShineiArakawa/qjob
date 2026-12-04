//! Database URL handling.

use std::str::FromStr;

use sqlx::postgres::PgConnectOptions;

use crate::DbError;

/// Strips the `+psycopg` driver suffix from the URL scheme.
#[must_use]
pub fn normalize_url(raw: &str) -> String {
    raw.replacen("postgresql+psycopg://", "postgresql://", 1)
}

/// Parses a raw URL into connect options without leaking the URL on failure.
pub(crate) fn parse_options(raw: &str) -> Result<PgConnectOptions, DbError> {
    PgConnectOptions::from_str(&normalize_url(raw))
        .map_err(|_| DbError::InvalidUrl("the database URL is not a valid PostgreSQL URL".into()))
}

/// Describes the target as `host:port/database`, without user name or password.
///
/// # Errors
///
/// Returns [`DbError::InvalidUrl`] if the URL cannot be parsed.
pub fn describe_target(url: &str) -> Result<String, DbError> {
    let options = parse_options(url)?;
    Ok(format!(
        "{}:{}/{}",
        options.get_host(),
        options.get_port(),
        options.get_database().unwrap_or_default()
    ))
}
