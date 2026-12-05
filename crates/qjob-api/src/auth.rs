//! Token issuing and identity types.

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Request body of `POST /auth/token`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TokenCreateRequest {
    /// OS username the token is issued to.
    pub username: String,
}

/// Response of `POST /auth/token`; `Debug` hides the token.
#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TokenResponse {
    /// The raw token, shown only once.
    pub token: String,
    /// Username the token belongs to.
    pub username: String,
}

/// Response of `GET /auth/whoami`: who the daemon takes the caller for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WhoAmIResponse {
    /// Username the caller's token belongs to.
    pub username: String,
    /// Whether that user is an admin.
    pub admin: bool,
}

impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse")
            .field("token", &"<redacted>")
            .field("username", &self.username)
            .finish()
    }
}
