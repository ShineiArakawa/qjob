//! Extractors whose rejections are problem responses.
//!
//! They wrap axum's extractors and keep their names, which utoipa's `axum_extras` reads
//! to document the request body and the path and query parameters.
//!
//! A malformed or mistyped value, and a body without a JSON content type, is a 422 whose
//! `detail` is axum's rejection text; a body over axum's default limit (2 MiB) keeps its 413.
//! A rejection that is the route's fault (5xx) is internal.

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::ApiError;

/// JSON request body; also usable as a JSON response.
#[derive(Clone, Copy, Debug, Default)]
pub struct Json<T>(pub T);

/// Query string parameters.
#[derive(Clone, Copy, Debug, Default)]
pub struct Query<T>(pub T);

/// Path parameters.
#[derive(Clone, Copy, Debug)]
pub struct Path<T>(pub T);

fn rejected(status: StatusCode, text: String) -> ApiError {
    if status.is_server_error() {
        ApiError::Internal(anyhow::anyhow!(text))
    } else if status == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::PayloadTooLarge(text)
    } else {
        ApiError::Unprocessable(text)
    }
}

impl<T, S> FromRequest<S> for Json<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        axum::Json::from_request(req, state)
            .await
            .map(|axum::Json(value)| Self(value))
            .map_err(|r| rejected(r.status(), r.body_text()))
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

impl<T, S> FromRequestParts<S> for Query<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        axum::extract::Query::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Query(value)| Self(value))
            .map_err(|r| rejected(r.status(), r.body_text()))
    }
}

impl<T, S> FromRequestParts<S> for Path<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        axum::extract::Path::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Path(value)| Self(value))
            .map_err(|r| rejected(r.status(), r.body_text()))
    }
}
