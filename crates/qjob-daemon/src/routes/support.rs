//! Helpers shared by the route handlers and the reservations behind them.

use tokio::task::spawn_blocking;

use crate::error::ApiError;
use crate::jobenv::find_user;

/// Runs blocking `work` off the async threads.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    spawn_blocking(work)
        .await
        .map_err(|e| ApiError::Internal(e.into()))
}

/// The uid of `name`; `None` when there is no such account, an error when the lookup fails.
pub(super) fn account_uid(name: &str) -> Result<Option<u32>, ApiError> {
    find_user(name)
        .map(|user| user.map(|user| user.uid.as_raw()))
        .map_err(|e| ApiError::Internal(anyhow::Error::new(e).context("looking up an OS account")))
}

/// A count as the API reports it.
pub(crate) fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// `ids` as `[1, 2, 3]`.
pub(super) fn id_list(ids: &[u32]) -> String {
    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
    format!("[{}]", ids.join(", "))
}
