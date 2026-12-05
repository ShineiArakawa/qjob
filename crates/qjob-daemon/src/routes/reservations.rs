//! Reservations: listing, creation, changes and release (design §9).

use axum::extract::State;
use axum::http::StatusCode;
use qjob_api::problem::Problem;
use qjob_api::reservation::{
    ReservationCreateRequest, ReservationListResponse, ReservationResponse,
    ReservationUpdateRequest,
};
use qjob_core::units::py_repr;

use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::extract::{Json, Path};
use crate::reservations::{self, Refusal};
use crate::state::AppState;

/// Longest reservation name, in characters.
const MAX_NAME_CHARS: usize = 64;

impl From<Refusal> for ApiError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Forbidden(detail) => Self::Forbidden(detail),
            Refusal::NotFound(detail) => Self::NotFound(detail),
            Refusal::Conflict(detail) => Self::Conflict(detail),
            Refusal::Invalid(detail) => Self::Unprocessable(detail),
            // As `POST /auth/token` answers for a user without an account.
            Refusal::NoAccount(detail) => Self::BadRequest(detail),
            Refusal::Internal(err) => Self::Internal(err),
        }
    }
}

/// Refuses a name that is empty, longer than [`MAX_NAME_CHARS`], has a control character, or
/// cannot be the last segment of `/reservations/{name}`.
fn check_name(name: &str) -> Result<(), ApiError> {
    if name.is_empty() {
        return Err(ApiError::Unprocessable(
            "Reservation name must not be empty.".to_owned(),
        ));
    }
    let why = if name.chars().count() > MAX_NAME_CHARS {
        format!("is longer than {MAX_NAME_CHARS} characters")
    } else if name.contains(char::is_control) {
        "contains a control character".to_owned()
    } else if name.contains('/') || name == "." || name == ".." {
        "cannot be a URL path segment: it must not contain '/' or be '.' or '..'".to_owned()
    } else {
        return Ok(());
    };
    Err(ApiError::Unprocessable(format!(
        "Reservation name {} {why}.",
        py_repr(name)
    )))
}

/// Refuses an empty user name or one with a control character; `what` names the field.
fn check_user(what: &str, name: &str) -> Result<(), ApiError> {
    if name.is_empty() {
        return Err(ApiError::Unprocessable(format!(
            "{what} must not be empty."
        )));
    }
    if name.contains(char::is_control) {
        return Err(ApiError::Unprocessable(format!(
            "{what} {} contains a control character.",
            py_repr(name)
        )));
    }
    Ok(())
}

/// List reservations
///
/// Every reservation with its usage and, while pending, what it waits for; and who may create
/// reservations. Any authenticated user may list them.
#[utoipa::path(
    get,
    path = "/reservations",
    tag = "reservations",
    responses(
        (status = OK, description = "All reservations and the reservation settings.",
         body = ReservationListResponse),
    ),
)]
pub(super) async fn list_reservations(
    State(state): State<AppState>,
    _user: CurrentUser,
) -> Result<Json<ReservationListResponse>, ApiError> {
    Ok(Json(reservations::list(&state.pool).await?))
}

/// Create a reservation
///
/// Sets GPUs, CPUs and memory aside for the owner and the members until the end. In `admin`
/// mode only admins create reservations; in `self` mode anyone does, as the owner. Only admins
/// name another owner or make one without end. It is `pending` while jobs of other users hold
/// its IDs or its memory, then `active`.
#[utoipa::path(
    post,
    path = "/reservations",
    tag = "reservations",
    request_body = ReservationCreateRequest,
    responses(
        (status = CREATED, description = "The reservation, active or pending.",
         body = ReservationResponse),
        (status = BAD_REQUEST, description = "A member has no OS account.",
         body = Problem, content_type = "application/problem+json"),
        (status = FORBIDDEN, description = "The caller may not create this reservation.",
         body = Problem, content_type = "application/problem+json"),
        (status = CONFLICT, description = "Another reservation holds the GPUs, the CPUs, the \
         name or a member.",
         body = Problem, content_type = "application/problem+json"),
        (status = UNPROCESSABLE_ENTITY, description = "A value is malformed or beyond a limit.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn create_reservation(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(request): Json<ReservationCreateRequest>,
) -> Result<(StatusCode, Json<ReservationResponse>), ApiError> {
    request.validate().map_err(ApiError::Unprocessable)?;
    if let Some(name) = &request.name {
        check_name(name)?;
    }
    if let Some(owner) = &request.owner {
        check_user("Owner", owner)?;
    }
    for member in &request.members {
        check_user("Member", member)?;
    }
    let reservation = reservations::create(&state, &user, request).await?;
    Ok((StatusCode::CREATED, Json(reservation)))
}

/// Get a reservation
///
/// Any authenticated user may look up any reservation.
#[utoipa::path(
    get,
    path = "/reservations/{name}",
    tag = "reservations",
    params(("name" = String, Path, description = "The reservation's name.")),
    responses(
        (status = OK, description = "The reservation.", body = ReservationResponse),
        (status = NOT_FOUND, description = "No such reservation.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn get_reservation(
    State(state): State<AppState>,
    _user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<ReservationResponse>, ApiError> {
    Ok(Json(reservations::show(&state.pool, &name).await?))
}

/// Change a reservation
///
/// Only the fields that are set change. New GPUs without `cpus` or `mem_mb` get their share;
/// a change of GPUs, CPUs or memory may send the reservation back to `pending`. In `self` mode
/// the owner and admins change it, and a request that removes only the caller from the members
/// lets a member leave; in `admin` mode only admins change it.
#[utoipa::path(
    patch,
    path = "/reservations/{name}",
    tag = "reservations",
    params(("name" = String, Path, description = "The reservation's name.")),
    request_body = ReservationUpdateRequest,
    responses(
        (status = OK, description = "The reservation after the change.",
         body = ReservationResponse),
        (status = BAD_REQUEST, description = "An added member has no OS account.",
         body = Problem, content_type = "application/problem+json"),
        (status = FORBIDDEN, description = "The caller may not make this change.",
         body = Problem, content_type = "application/problem+json"),
        (status = NOT_FOUND, description = "No such reservation.",
         body = Problem, content_type = "application/problem+json"),
        (status = CONFLICT, description = "Another reservation holds the GPUs, the CPUs or an \
         added member; the owner would be removed; or its jobs use more memory.",
         body = Problem, content_type = "application/problem+json"),
        (status = UNPROCESSABLE_ENTITY, description = "A value is malformed or beyond a limit.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn update_reservation(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(request): Json<ReservationUpdateRequest>,
) -> Result<Json<ReservationResponse>, ApiError> {
    request.validate().map_err(ApiError::Unprocessable)?;
    for member in request.add_members.iter().chain(&request.remove_members) {
        check_user("Member", member)?;
    }
    Ok(Json(
        reservations::change(&state, &user, &name, request).await?,
    ))
}

/// Release a reservation
///
/// Its GPUs, CPUs and memory return to the shared pool; the jobs it started keep running.
/// In `self` mode the owner and admins release it; in `admin` mode only admins.
#[utoipa::path(
    delete,
    path = "/reservations/{name}",
    tag = "reservations",
    params(("name" = String, Path, description = "The reservation's name.")),
    responses(
        (status = NO_CONTENT, description = "The reservation is gone."),
        (status = FORBIDDEN, description = "The caller may not release it.",
         body = Problem, content_type = "application/problem+json"),
        (status = NOT_FOUND, description = "No such reservation.",
         body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(super) async fn release_reservation(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    reservations::release(&state, &user, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}
