//! Queries on `qjob.tokens`.

use sqlx::PgExecutor;

use crate::DbError;

/// Stores a token hash for a user.
///
/// Returns `false` when the user already has a token or the hash is taken.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn insert_token<'e>(
    ex: impl PgExecutor<'e>,
    username: &str,
    token_hash: &str,
) -> Result<bool, DbError> {
    let result = sqlx::query!(
        "INSERT INTO qjob.tokens (username, token_hash) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        username,
        token_hash,
    )
    .execute(ex)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Looks up the user who owns a token hash.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn user_for_token_hash<'e>(
    ex: impl PgExecutor<'e>,
    token_hash: &str,
) -> Result<Option<String>, DbError> {
    Ok(sqlx::query_scalar!(
        "SELECT username FROM qjob.tokens WHERE token_hash = $1",
        token_hash,
    )
    .fetch_optional(ex)
    .await?)
}
