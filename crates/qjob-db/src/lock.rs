//! The scheduler's advisory lock.

use sqlx::{Connection, PgConnection};

use crate::url::parse_options;
use crate::{ADVISORY_LOCK_KEY, DbError};

/// A session-level advisory lock held on a dedicated connection.
///
/// Dropping the value closes the connection, which frees the lock.
#[derive(Debug)]
pub struct SchedulerLock {
    conn: PgConnection,
}

impl SchedulerLock {
    /// Takes the lock, or returns `None` if another session holds it.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is invalid or the connection fails.
    pub async fn try_acquire(url: &str) -> Result<Option<Self>, DbError> {
        let options = parse_options(url)?.application_name("qjob-lock");
        let mut conn = PgConnection::connect_with(&options).await?;
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(ADVISORY_LOCK_KEY)
            .fetch_one(&mut conn)
            .await?;
        if acquired {
            Ok(Some(Self { conn }))
        } else {
            conn.close().await?;
            Ok(None)
        }
    }

    /// Whether the lock connection still responds.
    pub async fn is_alive(&mut self) -> bool {
        self.conn.ping().await.is_ok()
    }

    /// Unlocks and closes the connection.
    ///
    /// # Errors
    ///
    /// Returns an error if the unlock or the close fails.
    pub async fn release(mut self) -> Result<(), DbError> {
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(ADVISORY_LOCK_KEY)
            .execute(&mut self.conn)
            .await?;
        self.conn.close().await?;
        Ok(())
    }
}
