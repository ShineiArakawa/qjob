//! Health, authentication, problem responses, extractors and the `OpenAPI` document.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::header::{ALLOW, AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{Method, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use common::logs::Logs;
use common::{TestApp, assert_problem, default_host, expect_problem, parse_json, send};
use qjob_daemon::auth::{AdminPolicy, AdminUser, CurrentUser};
use qjob_daemon::error::ApiError;
use qjob_daemon::extract::{Json, Path, Query};
use qjob_daemon::state::AppState;
use serde_json::json;
use sqlx::PgPool;
use tracing::{Instrument, Level};

const INVALID_TOKEN: &str = "Invalid or missing token.";

// TestHealth

#[sqlx::test(migrations = false)]
async fn health_returns_ok(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, body) = app.call(Method::GET, "/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
}

#[sqlx::test(migrations = false)]
async fn requests_are_logged_at_debug_without_their_headers(pool: PgPool) {
    let logs = Logs::default();
    let mut app = TestApp::new(pool).await;
    let token = app.alice.clone();

    let (status, _, _) = app
        .call(Method::GET, "/jobs", Some(&token), None)
        .instrument(logs.span())
        .await;

    assert_eq!(status, StatusCode::OK);
    let debug = logs.at(Level::DEBUG);
    for message in ["started processing request", "finished processing request"] {
        assert!(debug.iter().any(|m| m == message), "{debug:#?}");
    }
    for level in [Level::INFO, Level::WARN, Level::ERROR] {
        assert_eq!(logs.at(level), Vec::<String>::new(), "{level}");
    }
    let written = logs.written();
    assert!(written.contains("uri=/jobs"), "{written}");
    assert!(!written.contains(&token), "{written}");
}

// Authentication

async fn whoami(user: CurrentUser) -> axum::Json<serde_json::Value> {
    axum::Json(json!({ "name": user.name, "admin": user.admin }))
}

async fn admin_only(AdminUser(user): AdminUser) -> String {
    user.name
}

fn auth_router(state: AppState) -> Router {
    Router::new()
        .route("/whoami", get(whoami))
        .route("/admin", get(admin_only))
        .with_state(state)
}

async fn auth_app(pool: PgPool) -> TestApp {
    TestApp::with_router(pool, default_host(), auth_router).await
}

/// Calls `/whoami` with a raw `Authorization` header value.
async fn whoami_with_header(
    app: &mut TestApp,
    value: &str,
) -> (StatusCode, axum::http::HeaderMap, serde_json::Value) {
    whoami_with_headers(app, &[value]).await
}

/// Calls `/whoami` with one `Authorization` header per value, in order.
async fn whoami_with_headers(
    app: &mut TestApp,
    values: &[&str],
) -> (StatusCode, axum::http::HeaderMap, serde_json::Value) {
    let request = values
        .iter()
        .fold(Request::get("/whoami"), |request, value| {
            request.header(AUTHORIZATION, *value)
        })
        .body(Body::empty())
        .unwrap();
    let (status, headers, bytes) = send(&mut app.router, request).await;
    (status, headers, parse_json(&bytes))
}

#[sqlx::test(migrations = false)]
async fn missing_token_is_401_problem(pool: PgPool) {
    let mut app = auth_app(pool).await;
    let (status, headers, body) = app.call(Method::GET, "/whoami", None, None).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNAUTHORIZED,
        INVALID_TOKEN,
    );
    assert_eq!(headers[WWW_AUTHENTICATE], "Bearer");
}

#[sqlx::test(migrations = false)]
async fn unknown_token_is_401(pool: PgPool) {
    let mut app = auth_app(pool).await;
    let (status, headers, body) = app
        .call(Method::GET, "/whoami", Some("not-a-token"), None)
        .await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNAUTHORIZED,
        INVALID_TOKEN,
    );
    assert_eq!(headers[WWW_AUTHENTICATE], "Bearer");
}

#[sqlx::test(migrations = false)]
async fn malformed_authorization_is_401(pool: PgPool) {
    let mut app = auth_app(pool).await;
    let alice = app.alice.clone();
    for value in [
        format!("Basic {alice}"),
        format!("Token {alice}"),
        alice.clone(),
        format!("Bearer  {alice}"),
        "Bearer".to_owned(),
        "Bearer ".to_owned(),
    ] {
        let (status, headers, body) = whoami_with_header(&mut app, &value).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNAUTHORIZED,
            INVALID_TOKEN,
        );
    }
}

#[sqlx::test(migrations = false)]
async fn several_authorization_headers_are_401(pool: PgPool) {
    let mut app = auth_app(pool).await;
    let alice = format!("Bearer {}", app.alice);
    let bob = format!("Bearer {}", app.bob);
    for values in [
        [alice.as_str(), "Bearer not-a-token"],
        ["Bearer not-a-token", alice.as_str()],
        [alice.as_str(), bob.as_str()],
        [alice.as_str(), alice.as_str()],
    ] {
        let (status, headers, body) = whoami_with_headers(&mut app, &values).await;
        assert_problem(
            status,
            &headers,
            &body,
            StatusCode::UNAUTHORIZED,
            INVALID_TOKEN,
        );
    }
}

#[sqlx::test(migrations = false)]
async fn bearer_scheme_is_case_insensitive(pool: PgPool) {
    let mut app = auth_app(pool).await;
    let alice = app.alice.clone();
    for scheme in ["bearer", "BEARER", "Bearer"] {
        let (status, _, body) = whoami_with_header(&mut app, &format!("{scheme} {alice}")).await;
        assert_eq!(status, StatusCode::OK, "scheme {scheme}");
        assert_eq!(body["name"], "alice");
    }
}

#[sqlx::test(migrations = false)]
async fn valid_token_identifies_user_and_admin_flag(pool: PgPool) {
    let mut app = auth_app(pool).await;
    let (alice, bob, admin) = (app.alice.clone(), app.bob.clone(), app.admin.clone());
    for (token, name, is_admin) in [
        (alice, "alice", false),
        (bob, "bob", false),
        (admin, "boss", true),
    ] {
        let (status, _, body) = app.call(Method::GET, "/whoami", Some(&token), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "name": name, "admin": is_admin }));
    }
}

#[sqlx::test(migrations = false)]
async fn admin_route_requires_admin(pool: PgPool) {
    let mut app = auth_app(pool).await;
    let alice = app.alice.clone();
    let (status, headers, body) = app.call(Method::GET, "/admin", Some(&alice), None).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::FORBIDDEN,
        "Admin privileges required.",
    );

    let (status, headers, body) = app.call(Method::GET, "/admin", None, None).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::UNAUTHORIZED,
        INVALID_TOKEN,
    );

    let admin = app.admin.clone();
    let request = Request::get("/admin")
        .header(AUTHORIZATION, format!("Bearer {admin}"))
        .body(Body::empty())
        .unwrap();
    let (status, _, bytes) = send(&mut app.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&bytes[..], b"boss");
}

#[sqlx::test(migrations = false)]
async fn database_error_is_500_not_401(pool: PgPool) {
    let mut app = auth_app(pool).await;
    app.pool.close().await;
    let alice = app.alice.clone();
    let (status, headers, body) = app.call(Method::GET, "/whoami", Some(&alice), None).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal server error.",
    );
}

#[test]
fn admin_policy() {
    let listed = AdminPolicy::new(Some("boss, carol"));
    assert!(listed.is_admin("boss"));
    assert!(listed.is_admin("carol"));
    assert!(!listed.is_admin("alice"));

    let default = AdminPolicy::new(None);
    assert!(default.is_admin("root"));
    assert!(!default.is_admin("alice"));

    let sparse = AdminPolicy::new(Some(" , boss ,,"));
    assert!(sparse.is_admin("boss"));
    assert!(!sparse.is_admin(""));
}

// Problem responses

#[tokio::test]
async fn api_error_statuses() {
    let secret = "password=hunter2 at db.internal";
    let cases = [
        (
            ApiError::BadRequest("bad".into()),
            StatusCode::BAD_REQUEST,
            "bad",
        ),
        (
            ApiError::Unauthorized("who".into()),
            StatusCode::UNAUTHORIZED,
            "who",
        ),
        (
            ApiError::Forbidden("no".into()),
            StatusCode::FORBIDDEN,
            "no",
        ),
        (
            ApiError::NotFound("gone".into()),
            StatusCode::NOT_FOUND,
            "gone",
        ),
        (
            ApiError::Conflict("busy".into()),
            StatusCode::CONFLICT,
            "busy",
        ),
        (
            ApiError::PayloadTooLarge("big".into()),
            StatusCode::PAYLOAD_TOO_LARGE,
            "big",
        ),
        (
            ApiError::Unprocessable("odd".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "odd",
        ),
        (
            ApiError::Internal(anyhow::anyhow!(secret).context("lookup failed")),
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error.",
        ),
        (
            ApiError::from(qjob_db::DbError::InvalidValue(secret.into())),
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error.",
        ),
        (
            ApiError::from(sqlx::Error::Protocol(secret.into())),
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error.",
        ),
    ];
    for (error, expected, detail) in cases {
        let (parts, body) = error.into_response().into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains("hunter2") && !text.contains("lookup"),
            "{text}"
        );
        assert_problem(
            parts.status,
            &parts.headers,
            &parse_json(&bytes),
            expected,
            detail,
        );
    }
}

#[sqlx::test(migrations = false)]
async fn unknown_path_is_404_problem(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let admin = app.admin.clone();
    let (status, headers, body) = app
        .call(Method::GET, "/no/such/path", Some(&admin), None)
        .await;
    assert_problem(status, &headers, &body, StatusCode::NOT_FOUND, "Not Found");
}

#[sqlx::test(migrations = false)]
async fn wrong_method_is_405_problem(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, headers, body) = app.call(Method::POST, "/health", None, None).await;
    assert_problem(
        status,
        &headers,
        &body,
        StatusCode::METHOD_NOT_ALLOWED,
        "Method Not Allowed",
    );
    assert!(headers[ALLOW].to_str().unwrap().contains("GET"));
}

// Extractors

#[derive(serde::Deserialize)]
struct Item {
    n: u32,
}

async fn body_n(Json(item): Json<Item>) -> String {
    item.n.to_string()
}

async fn query_n(Query(item): Query<Item>) -> String {
    item.n.to_string()
}

async fn path_n(Path(n): Path<u32>) -> String {
    n.to_string()
}

fn extract_router() -> Router {
    Router::new()
        .route("/body", post(body_n))
        .route("/query", get(query_n))
        .route("/path/{n}", get(path_n))
}

async fn send_to_extractors(
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let (status, headers, bytes) = send(&mut extract_router(), request).await;
    (status, headers, bytes.to_vec())
}

fn json_post(body: &'static str) -> Request<Body> {
    Request::post("/body")
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

/// Asserts a 422 problem whose detail starts with `prefix`.
fn assert_unprocessable(response: &(StatusCode, axum::http::HeaderMap, Vec<u8>), prefix: &str) {
    let (status, headers, bytes) = response;
    let problem = expect_problem(
        *status,
        headers,
        &parse_json(bytes),
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    assert!(problem.detail.starts_with(prefix), "{}", problem.detail);
}

#[tokio::test]
async fn extractors_pass_valid_values() {
    for request in [
        json_post(r#"{"n": 7}"#),
        Request::get("/query?n=7").body(Body::empty()).unwrap(),
        Request::get("/path/7").body(Body::empty()).unwrap(),
    ] {
        let (status, _, bytes) = send_to_extractors(request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, b"7");
    }
}

#[tokio::test]
async fn malformed_json_body_is_422_problem() {
    let response = send_to_extractors(json_post("{")).await;
    assert_unprocessable(&response, "Failed to parse the request body as JSON");
}

#[tokio::test]
async fn mistyped_json_body_is_422_problem() {
    let response = send_to_extractors(json_post(r#"{"n": "seven"}"#)).await;
    assert_unprocessable(&response, "Failed to deserialize the JSON body");
}

#[tokio::test]
async fn body_without_json_content_type_is_422_problem() {
    let request = Request::post("/body")
        .body(Body::from(r#"{"n": 7}"#))
        .unwrap();
    let response = send_to_extractors(request).await;
    assert_unprocessable(
        &response,
        "Expected request with `Content-Type: application/json`",
    );
}

#[tokio::test]
async fn wrong_typed_query_value_is_422_problem() {
    let request = Request::get("/query?n=seven").body(Body::empty()).unwrap();
    let response = send_to_extractors(request).await;
    assert_unprocessable(&response, "Failed to deserialize query string");
}

#[tokio::test]
async fn wrong_typed_path_value_is_422_problem() {
    let request = Request::get("/path/seven").body(Body::empty()).unwrap();
    let response = send_to_extractors(request).await;
    assert_unprocessable(&response, "Invalid URL");
}

#[sqlx::test(migrations = false)]
async fn oversized_body_is_413_problem(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    // axum's default limit is 2 MiB.
    let body = json!({ "script_path": "x".repeat(3 << 20) });
    let token = app.alice.clone();

    let (status, headers, body) = app
        .call(Method::POST, "/jobs", Some(&token), Some(body))
        .await;

    let problem = expect_problem(status, &headers, &body, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        problem
            .detail
            .starts_with("Failed to buffer the request body"),
        "{}",
        problem.detail
    );
}

// OpenAPI document

#[sqlx::test(migrations = false)]
async fn openapi_is_3_1(pool: PgPool) {
    let mut app = TestApp::new(pool).await;
    let (status, _, doc) = app.call(Method::GET, "/openapi.json", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(doc["openapi"].as_str().unwrap().starts_with("3.1"), "{doc}");
    assert_eq!(doc["info"]["version"], "2.0.0");
    assert_eq!(doc["info"]["title"], "qjob");
    assert!(doc["info"].get("license").is_none(), "{doc}");
    assert_eq!(
        doc["components"]["securitySchemes"]["bearer"],
        json!({ "type": "http", "scheme": "bearer" })
    );
    assert_eq!(doc["security"], json!([{ "bearer": [] }]));
    assert!(doc["components"]["schemas"]["Problem"].is_object());
    assert_eq!(doc["paths"]["/health"]["get"]["security"], json!([{}]));

    let request = Request::get("/docs").body(Body::empty()).unwrap();
    let (status, headers, _) = send(&mut app.router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
}
