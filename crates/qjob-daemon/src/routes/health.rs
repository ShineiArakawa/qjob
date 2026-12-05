//! Liveness check.

use serde::Serialize;
use utoipa::ToSchema;

use crate::extract::Json;

/// Body of `GET /health`.
#[derive(Serialize, ToSchema)]
pub(super) struct Health {
    /// Always `ok`.
    status: &'static str,
}

/// Health check
///
/// Answers while the server runs; needs no token.
#[utoipa::path(
    get,
    path = "/health",
    tag = "meta",
    security(()),
    responses((status = OK, description = "The server is up.", body = Health)),
)]
pub(super) async fn health() -> Json<Health> {
    Json(Health { status: "ok" })
}
