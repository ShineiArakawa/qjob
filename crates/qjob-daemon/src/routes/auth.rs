//! Token issuing and the caller's identity.

use axum::extract::State;
use axum::http::HeaderName;
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use qjob_api::auth::{TokenCreateRequest, TokenResponse, WhoAmIResponse};
use qjob_api::problem::Problem;
use qjob_core::units::py_repr;
use qjob_db::insert_token;

use super::support::{account_uid, blocking};
use crate::auth::{AdminUser, CurrentUser, generate_token, hash_token};
use crate::error::ApiError;
use crate::extract::Json;
use crate::state::AppState;

/// Identify the caller
///
/// The user the caller's token belongs to. Clients ask this instead of trusting their own
/// environment, which may name someone else.
#[utoipa::path(
    get,
    path = "/auth/whoami",
    tag = "auth",
    responses((status = OK, description = "The caller.", body = WhoAmIResponse)),
)]
pub(super) async fn whoami(user: CurrentUser) -> Json<WhoAmIResponse> {
    Json(WhoAmIResponse {
        username: user.name,
        admin: user.admin,
    })
}

/// Create an API token
///
/// Admin only. The user must have an OS account and no token yet. The token is shown in this
/// response only; the server keeps its SHA-256 hash.
#[utoipa::path(
    post,
    path = "/auth/token",
    tag = "auth",
    request_body = TokenCreateRequest,
    responses(
        (status = CREATED, description = "The token, shown once.", body = TokenResponse,
         headers(("Cache-Control" = String, description = "Always `no-store`."))),
        (status = BAD_REQUEST, description = "The user has no OS account.",
         body = Problem, content_type = "application/problem+json"),
        (status = FORBIDDEN, description = "The caller is not an admin.",
         body = Problem, content_type = "application/problem+json"),
        (status = CONFLICT, description = "The user already has a token.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn create_token(
    State(state): State<AppState>,
    _admin: AdminUser,
    Json(request): Json<TokenCreateRequest>,
) -> Result<
    (
        StatusCode,
        [(HeaderName, &'static str); 1],
        Json<TokenResponse>,
    ),
    ApiError,
> {
    let username = request.username;
    let name = username.clone();
    if blocking(move || account_uid(&name)).await??.is_none() {
        return Err(ApiError::BadRequest(format!(
            "OS user {} does not exist.",
            py_repr(&username)
        )));
    }
    let token = generate_token();
    if !insert_token(&state.pool, &username, &hash_token(&token)).await? {
        return Err(ApiError::Conflict(format!(
            "User {} already has a token. Revoke it first.",
            py_repr(&username)
        )));
    }
    tracing::info!(user = %username, "issued an API token");
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, "no-store")],
        Json(TokenResponse { token, username }),
    ))
}
