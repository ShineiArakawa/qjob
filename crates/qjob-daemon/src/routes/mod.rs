//! HTTP routes and their `OpenAPI` document.

mod auth;
mod docs;
mod health;
mod jobs;
mod reservations;
mod resources;
pub(crate) mod support;

pub use resources::resource_response;

use axum::Router;
use axum::http::StatusCode;
use problem_details::ProblemDetails;
use qjob_api::problem::Problem;
use tower_http::trace::TraceLayer;
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
use utoipa::{Modify, OpenApi};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::error::{ApiError, problem};
use crate::state::AppState;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "qjob",
        version = env!("CARGO_PKG_VERSION"),
        description = "A lightweight job scheduler designed for single-node lab-scale GPU servers.",
    ),
    modifiers(&BearerAuth),
    security(("bearer" = [])),
    components(schemas(Problem)),
)]
struct ApiDoc;

/// Declares the `bearer` scheme, which every operation requires unless it overrides `security`.
struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi
            .components
            .get_or_insert_default()
            .add_security_scheme(
                "bearer",
                SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
            );
    }
}

/// The documented routes; each one registered here appears in the `OpenAPI` document.
fn api() -> OpenApiRouter<AppState> {
    let mut doc = ApiDoc::openapi();
    // The derive reads Cargo's empty `CARGO_PKG_LICENSE` as a license named "".
    doc.info.license = None;
    OpenApiRouter::with_openapi(doc)
        .routes(routes!(health::health))
        .routes(routes!(jobs::submit_job, jobs::list))
        .routes(routes!(jobs::get, jobs::cancel_job))
        .routes(routes!(jobs::get_log))
        .routes(routes!(
            resources::get_resources,
            resources::update_resources
        ))
        .routes(routes!(
            reservations::list_reservations,
            reservations::create_reservation
        ))
        .routes(routes!(
            reservations::get_reservation,
            reservations::update_reservation,
            reservations::release_reservation
        ))
        .routes(routes!(auth::create_token))
        .routes(routes!(auth::whoami))
}

/// The API with `/openapi.json` and `/docs`; unknown paths and methods get problem responses.
///
/// Requests are logged at DEBUG (server errors at ERROR), without headers, so that no token is
/// logged.
pub fn router(state: AppState) -> Router {
    let (api, doc) = api().split_for_parts();
    api.merge(docs::router(doc))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn not_found() -> ApiError {
    ApiError::NotFound("Not Found".to_owned())
}

async fn method_not_allowed() -> ProblemDetails {
    problem(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
}
