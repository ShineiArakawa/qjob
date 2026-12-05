//! Helpers shared by the route handlers.

use nix::errno::Errno;
use tokio::task::spawn_blocking;

use crate::error::ApiError;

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
    if name.is_empty() || name.contains(['/', '\0']) {
        return Ok(None);
    }
    match nix::unistd::User::from_name(name) {
        Ok(user) => Ok(user.map(|u| u.uid.as_raw())),
        // POSIX lets getpwnam_r report an absent user with these instead of a null result.
        Err(Errno::ENOENT | Errno::ESRCH | Errno::EBADF | Errno::EPERM) => Ok(None),
        Err(e) => Err(ApiError::Internal(
            anyhow::Error::new(e).context("looking up an OS account"),
        )),
    }
}
