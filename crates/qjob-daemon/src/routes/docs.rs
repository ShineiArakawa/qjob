//! The `OpenAPI` document and its viewer.

use axum::routing::get;
use axum::{Json, Router};
use utoipa::openapi::OpenApi;
use utoipa_scalar::{Scalar, Servable};

/// `/openapi.json` and the Scalar viewer at `/docs`.
pub(super) fn router<S>(doc: OpenApi) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let viewer = Scalar::with_url("/docs", doc.clone()).title("qjob API");
    Router::new()
        .route("/openapi.json", get(move || async move { Json(doc) }))
        .merge(viewer)
}
