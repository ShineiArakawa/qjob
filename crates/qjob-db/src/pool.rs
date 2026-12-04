//! Connection pool.

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::DbError;
use crate::url::parse_options;

/// Connects a pool of at most `max_connections` to the (raw, unnormalised) URL.
///
/// # Errors
///
/// Returns an error if the URL is invalid or the server is unreachable.
pub async fn connect(url: &str, max_connections: u32) -> Result<PgPool, DbError> {
    let options = parse_options(url)?;
    Ok(PgPoolOptions::new()
        .max_connections(max_connections)
        .connect_with(options)
        .await?)
}
