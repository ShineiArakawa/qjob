//! Token issuing types.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Request body of `POST /auth/token`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TokenCreateRequest {
    /// OS username the token is issued to.
    pub username: String,
}

/// Response of `POST /auth/token`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TokenResponse {
    /// The raw token, shown only once.
    pub token: String,
    /// Username the token belongs to.
    pub username: String,
}
