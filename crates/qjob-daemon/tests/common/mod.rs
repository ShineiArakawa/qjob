//! Helpers for tests that drive the daemon's router or its engine in process.
#![allow(dead_code)]

pub mod engine_setup;
pub mod fake_supervisor;
pub mod logs;

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use qjob_api::problem::Problem;
use qjob_core::topology::Topology;
use qjob_daemon::auth::{AdminPolicy, generate_token, hash_token};
use qjob_daemon::engine::{EngineHandle, Event};
use qjob_daemon::inspect::Inspector;
use qjob_daemon::routes::router;
use qjob_daemon::state::{AppState, HostInfo};
use sqlx::PgPool;
use tokio::sync::mpsc;
use tower::{Service, ServiceExt};

/// A router over a migrated test database with tokens for alice, bob and the admin "boss".
pub struct TestApp {
    pub router: Router,
    pub pool: PgPool,
    /// Events the routes sent towards the engine.
    pub events: mpsc::UnboundedReceiver<Event>,
    pub alice: String,
    pub bob: String,
    pub admin: String,
}

/// A host with 16 CPUs and GPUs 0–15 on one node, without cgroup controllers.
pub fn default_host() -> HostInfo {
    let gpus: Vec<u32> = (0..16).collect();
    HostInfo {
        topology: Topology::flat(16, &gpus),
        controllers: None,
    }
}

impl TestApp {
    pub async fn new(pool: PgPool) -> Self {
        Self::with_host(pool, default_host()).await
    }

    pub async fn with_host(pool: PgPool, host: HostInfo) -> Self {
        Self::with_router(pool, host, router).await
    }

    /// Builds the app with another way to look at a submission's files.
    pub async fn with_inspector(pool: PgPool, inspector: Inspector) -> Self {
        Self::with_state(pool, default_host(), inspector, router).await
    }

    /// Builds the app around a router made from the state, e.g. a test-only one.
    pub async fn with_router(
        pool: PgPool,
        host: HostInfo,
        make_router: impl FnOnce(AppState) -> Router,
    ) -> Self {
        Self::with_state(pool, host, Inspector::InProcess, make_router).await
    }

    async fn with_state(
        pool: PgPool,
        host: HostInfo,
        inspector: Inspector,
        make_router: impl FnOnce(AppState) -> Router,
    ) -> Self {
        qjob_db::migrate(&pool).await.unwrap();
        let (engine, events) = EngineHandle::channel();
        let state = AppState {
            pool: pool.clone(),
            engine,
            admin: Arc::new(AdminPolicy::new(Some("boss"))),
            host: Arc::new(host),
            inspector,
            peer_check: false,
        };
        let alice = issue_token(&pool, "alice").await;
        let bob = issue_token(&pool, "bob").await;
        let admin = issue_token(&pool, "boss").await;
        Self {
            router: make_router(state),
            pool,
            events,
            alice,
            bob,
            admin,
        }
    }

    /// Sends a request with an optional bearer token and JSON body; parses the response as JSON.
    pub async fn call(
        &mut self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, HeaderMap, serde_json::Value) {
        let request = request(method, path, token, body);
        let (status, headers, bytes) = send(&mut self.router, request).await;
        (status, headers, parse_json(&bytes))
    }
}

/// A request with an optional bearer token and JSON body.
pub fn request(
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    match body {
        Some(json) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(json.to_string())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
}

/// Stores a fresh token for `username` and returns the raw token.
pub async fn issue_token(pool: &PgPool, username: &str) -> String {
    let token = generate_token();
    assert!(
        qjob_db::insert_token(pool, username, &hash_token(&token))
            .await
            .unwrap()
    );
    token
}

/// Sends one request through the router and collects the response.
pub async fn send(router: &mut Router, request: Request<Body>) -> (StatusCode, HeaderMap, Bytes) {
    let response = ServiceExt::<Request<Body>>::ready(router)
        .await
        .unwrap()
        .call(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, bytes)
}

/// The body as JSON, or `Null` when it is empty.
pub fn parse_json(bytes: &[u8]) -> serde_json::Value {
    if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(bytes).expect("response body is JSON")
    }
}

/// Asserts a problem response with the given status and returns its body.
///
/// The body must have exactly the members `type`, `title`, `status` and `detail`;
/// `Problem` alone would accept a missing `type`, `title` or `status` through its defaults.
pub fn expect_problem(
    status: StatusCode,
    headers: &HeaderMap,
    body: &serde_json::Value,
    expected: StatusCode,
) -> Problem {
    assert_eq!(status, expected, "body: {body}");
    assert_eq!(headers[CONTENT_TYPE], "application/problem+json");
    let mut members: Vec<&str> = body
        .as_object()
        .expect("problem body is an object")
        .keys()
        .map(String::as_str)
        .collect();
    members.sort_unstable();
    assert_eq!(
        members,
        ["detail", "status", "title", "type"],
        "body: {body}"
    );
    let problem: Problem = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(problem.type_, "about:blank");
    assert_eq!(problem.title, expected.canonical_reason().unwrap());
    assert_eq!(problem.status, expected.as_u16());
    problem
}

/// Asserts a problem response with the given status and detail.
pub fn assert_problem(
    status: StatusCode,
    headers: &HeaderMap,
    body: &serde_json::Value,
    expected: StatusCode,
    detail: &str,
) {
    assert_eq!(
        expect_problem(status, headers, body, expected).detail,
        detail
    );
}
