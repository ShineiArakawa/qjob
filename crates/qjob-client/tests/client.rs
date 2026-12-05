//! The API client against small in-process servers on `127.0.0.1:0`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{Query, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use qjob_api::job::{
    DEFAULT_LOG_MAX_BYTES, JobListQuery, JobListResponse, JobLogQuery, JobLogResponse, JobResponse,
    JobSubmitRequest,
};
use qjob_api::reservation::{
    ReservationCreateRequest, ReservationListResponse, ReservationMode, ReservationResponse,
    ReservationStatus, ReservationUpdateRequest,
};
use qjob_api::resource::{ResourceResponse, ResourceUpdateRequest};
use qjob_client::{Client, ClientConfig, ClientError, DEFAULT_API_URL, PAGE_SIZE, TIMEOUT};
use qjob_core::job::JobStatus;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

// Helpers

/// What a test server saw of one request.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    query: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

impl Seen {
    fn params(&self) -> HashMap<String, String> {
        Query::<HashMap<String, String>>::try_from_uri(
            &format!("/?{}", self.query).parse().unwrap(),
        )
        .unwrap()
        .0
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

type Respond = dyn Fn(&Seen) -> Response + Send + Sync;

/// A server that records requests and answers them with a closure; stops on drop.
struct Server {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(respond: impl Fn(&Seen) -> Response + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = router(Arc::clone(&seen), Arc::new(respond));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            url: format!("http://{addr}"),
            seen,
            task,
        }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn client(&self) -> Client {
        Client::new(config(&self.url)).unwrap()
    }
}

fn router(seen: Arc<Mutex<Vec<Seen>>>, respond: Arc<Respond>) -> Router {
    Router::new().fallback(move |request: Request| {
        let seen = Arc::clone(&seen);
        let respond = Arc::clone(&respond);
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX)
                .await
                .unwrap()
                .to_vec();
            let entry = Seen {
                method: parts.method.to_string(),
                path: parts.uri.path().to_owned(),
                query: parts.uri.query().unwrap_or_default().to_owned(),
                authorization: parts
                    .headers
                    .get(header::AUTHORIZATION)
                    .map(|v| v.to_str().unwrap().to_owned()),
                body,
            };
            let response = respond(&entry);
            seen.lock().unwrap().push(entry);
            response
        }
    })
}

fn config(url: &str) -> ClientConfig {
    ClientConfig {
        api_url: url.to_owned(),
        token: Some("tok".to_owned()),
        token_path: None,
        ca_cert: None,
    }
}

fn json_response(status: StatusCode, value: &impl serde::Serialize) -> Response {
    (status, axum::Json(serde_json::to_value(value).unwrap())).into_response()
}

fn problem(status: StatusCode, detail: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/problem+json")
        .body(Body::from(
            json!({"type": "about:blank", "title": "t", "status": status.as_u16(), "detail": detail})
                .to_string(),
        ))
        .unwrap()
}

fn job(id: &str, status: JobStatus) -> JobResponse {
    JobResponse {
        id: id.to_owned(),
        user: "alice".into(),
        name: Some("train".into()),
        status,
        req_cpus: 2,
        req_gpus: 1,
        req_mem_mb: 1024,
        priority: 50,
        submitted_at: Some("2026-05-01T00:00:00Z".parse().unwrap()),
        started_at: None,
        finished_at: None,
        exit_code: None,
        log_stdout: None,
        log_stderr: None,
        workdir: Some("/w".into()),
        walltime_sec: Some(3600),
        assigned_cpus: vec![],
        assigned_gpus: vec![],
        fail_reason: None,
        peak_mem_mb: None,
        script_path: Some("/w/job.sh".into()),
        reservation: None,
        wait_reason: None,
    }
}

fn page(jobs: Vec<JobResponse>, total: u64, offset: u64) -> JobListResponse {
    JobListResponse {
        jobs,
        total,
        limit: PAGE_SIZE,
        offset,
    }
}

fn resources() -> ResourceResponse {
    ResourceResponse {
        total_cpus: 8,
        total_gpus: 4,
        total_mem_mb: 65536,
        max_walltime_sec: None,
        gpu_ids: vec![0, 1, 2, 3],
        used_cpus: 1,
        used_gpus: 1,
        used_mem_mb: 1024,
        free_gpu_ids: vec![0, 2, 3],
        max_contiguous_free_gpus: 2,
        enforce_mem: false,
        mem_enforced: false,
        numa_nodes: vec![],
        reservation_mode: ReservationMode::Admin,
        reservation_max_gpus: None,
        reservation_max_sec: None,
        shared: None,
    }
}

fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        vars.iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| OsString::from(*v))
    }
}

fn write_token(dir: &Path, text: &str) -> PathBuf {
    let path = dir.join("token");
    fs::write(&path, text).unwrap();
    path
}

// Configuration

#[test]
fn defaults_read_the_token_below_home() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/qjob");
    fs::create_dir_all(&dir).unwrap();
    write_token(&dir, "  secret\n");

    let config = ClientConfig::from_lookup(env(&[]), Some(home.path().to_owned())).unwrap();

    assert_eq!(config.api_url, DEFAULT_API_URL);
    assert_eq!(config.token.as_deref(), Some("secret"));
    assert_eq!(config.token_path, Some(dir.join("token")));
    assert_eq!(config.ca_cert, None);
}

#[test]
fn environment_overrides_and_trailing_slashes_are_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let token = write_token(tmp.path(), "\tabc \n");
    let vars = [
        ("QJOB_API_URL", "https://qjob.example:9000//"),
        ("QJOB_TOKEN_PATH", token.to_str().unwrap()),
        ("QJOB_CA_CERT", "/etc/ca.pem"),
    ];

    let config = ClientConfig::from_lookup(env(&vars), None).unwrap();

    assert_eq!(config.api_url, "https://qjob.example:9000");
    assert_eq!(config.token.as_deref(), Some("abc"));
    assert_eq!(config.ca_cert, Some(PathBuf::from("/etc/ca.pem")));
}

#[tokio::test]
async fn missing_token_file_fails_each_request_with_pythons_message() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("absent");
    let vars = [
        ("QJOB_API_URL", "http://127.0.0.1:1"),
        ("QJOB_TOKEN_PATH", path.to_str().unwrap()),
    ];
    let config = ClientConfig::from_lookup(env(&vars), None).unwrap();
    assert_eq!(config.token, None);

    let error = Client::new(config).unwrap().resources().await.unwrap_err();

    assert!(matches!(error, ClientError::Token(_)), "{error:?}");
    assert_eq!(
        error.to_string(),
        format!(
            "No API token found at {}. Please ask your administrator for a token and save it to \
             this file.",
            path.display()
        )
    );
}

#[test]
fn unreadable_token_file_is_a_token_error_naming_it() {
    let tmp = tempfile::tempdir().unwrap();
    let vars = [("QJOB_TOKEN_PATH", tmp.path().to_str().unwrap())];

    let error = ClientConfig::from_lookup(env(&vars), None).unwrap_err();

    assert!(matches!(error, ClientError::Token(_)), "{error:?}");
    assert!(
        error.to_string().contains(tmp.path().to_str().unwrap()),
        "{error}"
    );
}

#[test]
fn no_home_and_no_token_path_is_a_token_error() {
    let error = ClientConfig::from_lookup(env(&[]), None).unwrap_err();
    assert!(matches!(error, ClientError::Token(_)), "{error:?}");
}

#[test]
fn debug_output_never_shows_the_token() {
    let config = ClientConfig {
        token: Some("hunter2-secret".into()),
        ..config("http://x")
    };
    let client = Client::new(config.clone()).unwrap();

    assert!(!format!("{config:?}").contains("hunter2"));
    assert!(!format!("{client:?}").contains("hunter2"));
}

#[test]
fn constants_match_the_python_client() {
    assert_eq!(DEFAULT_API_URL, "http://127.0.0.1:8000");
    assert_eq!(TIMEOUT.as_secs(), 10);
    assert_eq!(PAGE_SIZE, 1000);
}

// Requests and responses

#[tokio::test]
async fn bearer_token_is_sent() {
    let server = Server::start(|_| json_response(StatusCode::OK, &resources())).await;

    server.client().resources().await.unwrap();

    let seen = server.seen();
    assert_eq!(seen[0].authorization.as_deref(), Some("Bearer tok"));
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.as_str()),
        ("GET", "/resources")
    );
}

#[tokio::test]
async fn health_needs_no_token() {
    let server = Server::start(|_| json_response(StatusCode::OK, &json!({"status": "ok"}))).await;

    server.client().health().await.unwrap();

    let seen = server.seen();
    assert_eq!(seen[0].path, "/health");
    assert_eq!(seen[0].authorization, None);
}

#[tokio::test]
async fn list_parses_the_response() {
    let body = page(vec![job("j1", JobStatus::Queued)], 1, 0);
    let server = Server::start(move |_| json_response(StatusCode::OK, &body)).await;
    let query = JobListQuery {
        user: Some("alice".into()),
        ..default_query()
    };

    let got = server.client().jobs(&query).await.unwrap();

    assert_eq!(got.jobs.len(), 1);
    assert_eq!(got.jobs[0].user, "alice");
    assert_eq!(got.jobs[0].status, JobStatus::Queued);
}

fn default_query() -> JobListQuery {
    JobListQuery {
        user: None,
        all_users: false,
        state: None,
        since: None,
        sort: "submitted".into(),
        limit: 100,
        offset: 0,
    }
}

#[tokio::test]
async fn list_query_carries_every_filter_as_the_daemon_parses_it() {
    let server = Server::start(|_| json_response(StatusCode::OK, &page(vec![], 0, 0))).await;
    let since: Timestamp = "2026-05-01T00:00:00Z".parse().unwrap();
    let query = JobListQuery {
        user: Some("a b&c".into()),
        all_users: true,
        state: Some("queued,running".into()),
        since: Some(since),
        sort: "priority".into(),
        limit: 7,
        offset: 14,
    };

    server.client().jobs(&query).await.unwrap();

    let seen = &server.seen()[0];
    assert_eq!(seen.path, "/jobs");
    let params = seen.params();
    assert_eq!(params["user"], "a b&c");
    assert_eq!(params["all_users"], "true");
    assert_eq!(params["state"], "queued,running");
    assert_eq!(params["since"], "2026-05-01T00:00:00Z");
    assert_eq!(params["sort"], "priority");
    assert_eq!(params["limit"], "7");
    assert_eq!(params["offset"], "14");
    assert_eq!(params.len(), 7);
    // The daemon's extractor reads the same string back into the same query.
    let parsed =
        Query::<JobListQuery>::try_from_uri(&format!("/jobs?{}", seen.query).parse().unwrap())
            .unwrap();
    assert_eq!(parsed.0, query);
}

#[tokio::test]
async fn list_query_omits_unset_filters() {
    let server = Server::start(|_| json_response(StatusCode::OK, &page(vec![], 0, 0))).await;

    server.client().jobs(&default_query()).await.unwrap();

    let params = server.seen()[0].params();
    let mut keys: Vec<_> = params.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["limit", "offset", "sort"]);
}

#[tokio::test]
async fn log_query_carries_stream_and_max_bytes() {
    let server = Server::start(|_| {
        json_response(
            StatusCode::OK,
            &JobLogResponse {
                job_id: "j".into(),
                stream: "stderr".into(),
                content: "tail\n".into(),
            },
        )
    })
    .await;

    let text = server.client().log("j", "stderr").await.unwrap();
    let query = JobLogQuery {
        stream: "stdout".into(),
        max_bytes: 4096,
    };
    server.client().log_tail("j", &query).await.unwrap();

    assert_eq!(text, "tail\n");
    let seen = server.seen();
    assert_eq!(seen[0].path, "/jobs/j/log");
    let first = seen[0].params();
    assert_eq!(first["stream"], "stderr");
    assert_eq!(first["max_bytes"], DEFAULT_LOG_MAX_BYTES.to_string());
    assert_eq!(first.len(), 2);
    let parsed =
        Query::<JobLogQuery>::try_from_uri(&format!("/log?{}", seen[1].query).parse().unwrap())
            .unwrap();
    assert_eq!(parsed.0, query);
}

#[tokio::test]
async fn submit_posts_the_request_and_decodes_the_job() {
    let server =
        Server::start(|_| json_response(StatusCode::CREATED, &job("new", JobStatus::Queued))).await;
    let request = JobSubmitRequest {
        script_path: "/s.sh".into(),
        workdir: Some("/w".into()),
        overrides: vec!["--cpus".into(), "4".into()],
    };

    let got = server.client().submit(&request).await.unwrap();

    assert_eq!(got.id, "new");
    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("POST", "/jobs")
    );
    assert_eq!(
        seen.json(),
        json!({"script_path": "/s.sh", "workdir": "/w", "overrides": ["--cpus", "4"]})
    );
}

#[tokio::test]
async fn job_and_cancel_use_their_methods_and_decode() {
    let server =
        Server::start(|_| json_response(StatusCode::OK, &job("j1", JobStatus::Cancelling))).await;
    let client = server.client();

    let got = client.job("j1").await.unwrap().unwrap();
    let cancelled = client.cancel("j1").await.unwrap().unwrap();

    assert_eq!(got.id, "j1");
    assert_eq!(cancelled.status, JobStatus::Cancelling);
    let seen = server.seen();
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.as_str()),
        ("GET", "/jobs/j1")
    );
    assert_eq!(
        (seen[1].method.as_str(), seen[1].path.as_str()),
        ("DELETE", "/jobs/j1")
    );
}

#[tokio::test]
async fn not_found_is_none() {
    let server = Server::start(|_| problem(StatusCode::NOT_FOUND, "Job 'x' not found.")).await;
    let client = server.client();

    assert!(client.job("x").await.unwrap().is_none());
    assert!(client.cancel("x").await.unwrap().is_none());
}

#[tokio::test]
async fn other_error_statuses_of_job_and_cancel_are_errors() {
    let server = Server::start(|_| problem(StatusCode::FORBIDDEN, "Access denied.")).await;
    let client = server.client();

    for error in [
        client.job("x").await.unwrap_err(),
        client.cancel("x").await.unwrap_err(),
    ] {
        assert!(
            matches!(&error, ClientError::Api { status: 403, detail } if detail == "Access denied.")
        );
    }
}

#[tokio::test]
async fn job_ids_are_path_segments() {
    let server = Server::start(|_| problem(StatusCode::NOT_FOUND, "no")).await;
    let client = server.client();

    client.job("a/b?c#d e%").await.unwrap();
    client.cancel("../x").await.unwrap();
    client.log("a/b", "stdout").await.unwrap_err();

    let seen = server.seen();
    assert_eq!(seen[0].path, "/jobs/a%2Fb%3Fc%23d%20e%25");
    assert_eq!(seen[0].query, "");
    assert_eq!(seen[1].path, "/jobs/..%2Fx");
    assert_eq!(seen[2].path, "/jobs/a%2Fb/log");
}

#[tokio::test]
async fn dot_segments_never_reach_the_server() {
    let server = Server::start(|_| problem(StatusCode::NOT_FOUND, "no")).await;
    let client = server.client();

    assert!(client.job("..").await.unwrap().is_none());
    assert!(client.cancel(".").await.unwrap().is_none());

    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn problem_json_detail_is_surfaced() {
    let server = Server::start(|_| problem(StatusCode::CONFLICT, "x")).await;

    let error = server.client().cancel("j").await.unwrap_err();

    assert!(
        matches!(&error, ClientError::Api { status: 409, detail } if detail == "x"),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "API request failed [409]: x");
}

#[tokio::test]
async fn plain_detail_json_is_surfaced() {
    let server =
        Server::start(|_| json_response(StatusCode::BAD_REQUEST, &json!({"detail": "x"}))).await;

    let error = server.client().jobs(&default_query()).await.unwrap_err();

    assert!(
        matches!(&error, ClientError::Api { status: 400, detail } if detail == "x"),
        "{error:?}"
    );
}

#[tokio::test]
async fn non_json_error_bodies_give_the_status_text() {
    let server =
        Server::start(|_| (StatusCode::BAD_GATEWAY, "<html>upstream down</html>").into_response())
            .await;

    let error = server.client().resources().await.unwrap_err();

    assert!(
        matches!(&error, ClientError::Api { status: 502, detail } if detail == "Bad Gateway"),
        "{error:?}"
    );
}

#[tokio::test]
async fn redirects_are_errors_and_not_followed() {
    let server = Server::start(|_| {
        Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, "/elsewhere")
            .body(Body::empty())
            .unwrap()
    })
    .await;

    let error = server.client().resources().await.unwrap_err();

    assert!(
        matches!(error, ClientError::Api { status: 302, .. }),
        "{error:?}"
    );
    assert_eq!(server.seen().len(), 1);
}

#[tokio::test]
async fn an_undecodable_success_body_is_a_decode_error() {
    let server = Server::start(|_| (StatusCode::OK, "not json").into_response()).await;

    let error = server.client().resources().await.unwrap_err();

    assert!(matches!(error, ClientError::Decode(_)), "{error:?}");
}

#[tokio::test]
async fn resources_parse_the_free_gpu_fields() {
    let server = Server::start(|_| json_response(StatusCode::OK, &resources())).await;

    let got = server.client().resources().await.unwrap();

    assert_eq!(got.free_gpu_ids, [0, 2, 3]);
    assert_eq!(got.max_contiguous_free_gpus, 2);
}

#[tokio::test]
async fn set_resources_puts_only_the_set_fields() {
    let server = Server::start(|_| json_response(StatusCode::OK, &resources())).await;
    let request = ResourceUpdateRequest {
        total_cpus: Some(8),
        enforce_mem: Some(true),
        ..ResourceUpdateRequest::default()
    };

    server.client().set_resources(&request).await.unwrap();

    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("PUT", "/resources")
    );
    assert_eq!(seen.json(), json!({"total_cpus": 8, "enforce_mem": true}));
}

#[tokio::test]
async fn create_token_posts_the_username() {
    let server = Server::start(|_| {
        json_response(StatusCode::OK, &json!({"token": "raw", "username": "bob"}))
    })
    .await;

    let got = server.client().create_token("bob").await.unwrap();

    assert_eq!((got.token.as_str(), got.username.as_str()), ("raw", "bob"));
    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("POST", "/auth/token")
    );
    assert_eq!(seen.json(), json!({"username": "bob"}));
}

#[tokio::test]
async fn whoami_decodes_the_caller_and_takes_a_404_for_an_old_daemon() {
    let server = Server::start(|_| {
        json_response(StatusCode::OK, &json!({"username": "bob", "admin": true}))
    })
    .await;
    let me = server.client().whoami().await.unwrap().unwrap();
    assert_eq!((me.username.as_str(), me.admin), ("bob", true));
    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("GET", "/auth/whoami")
    );

    let old = Server::start(|_| problem(StatusCode::NOT_FOUND, "Not Found")).await;
    assert_eq!(old.client().whoami().await.unwrap(), None);
    let broken =
        Server::start(|_| problem(StatusCode::UNAUTHORIZED, "Invalid or missing token.")).await;
    assert!(broken.client().whoami().await.is_err());
}

// Reservations

fn reservation(name: &str) -> ReservationResponse {
    ReservationResponse {
        name: name.to_owned(),
        owner: "alice".into(),
        members: vec!["bob".into()],
        gpu_ids: vec![2, 3],
        cpu_ids: (16..32).collect(),
        mem_mb: 32768,
        status: ReservationStatus::Active,
        created_at: "2026-12-05T00:00:00Z".parse().unwrap(),
        activated_at: Some("2026-12-05T00:00:00Z".parse().unwrap()),
        expires_at: Some("2026-12-12T09:00:00Z".parse().unwrap()),
        duration_sec: None,
        used_gpus: 0,
        used_cpus: 0,
        used_mem_mb: 0,
        free_gpu_ids: vec![2, 3],
        blockers: vec![],
        mem_shortfall_mb: 0,
        ready_by: None,
    }
}

#[tokio::test]
async fn reservations_get_the_list() {
    let list = ReservationListResponse {
        reservations: vec![reservation("lab")],
        mode: ReservationMode::SelfService,
        max_gpus: Some(2),
        max_sec: None,
    };
    let body = list.clone();
    let server = Server::start(move |_| json_response(StatusCode::OK, &body)).await;

    assert_eq!(server.client().reservations().await.unwrap(), list);
    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str(), seen.body.len()),
        ("GET", "/reservations", 0)
    );
}

#[tokio::test]
async fn reservation_gets_one_and_takes_a_404_for_none() {
    let server = Server::start(|seen| {
        if seen.path == "/reservations/lab" {
            json_response(StatusCode::OK, &reservation("lab"))
        } else {
            problem(StatusCode::NOT_FOUND, "Reservation not found.")
        }
    })
    .await;
    let client = server.client();

    assert_eq!(
        client.reservation("lab").await.unwrap(),
        Some(reservation("lab"))
    );
    assert_eq!(client.reservation("a/b c").await.unwrap(), None);
    let seen = server.seen();
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.as_str()),
        ("GET", "/reservations/lab")
    );
    assert_eq!(seen[1].path, "/reservations/a%2Fb%20c");
}

#[tokio::test]
async fn create_reservation_posts_the_request() {
    let server = Server::start(|_| json_response(StatusCode::CREATED, &reservation("lab"))).await;
    let request = ReservationCreateRequest {
        name: Some("lab".into()),
        members: vec!["bob".into()],
        gpus: Some(2),
        until: Some("2026-12-12T09:00:00Z".parse().unwrap()),
        ..ReservationCreateRequest::default()
    };

    let created = server.client().create_reservation(&request).await.unwrap();

    assert_eq!(created, reservation("lab"));
    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("POST", "/reservations")
    );
    assert_eq!(
        seen.json(),
        json!({
            "name": "lab", "members": ["bob"], "gpus": 2,
            "until": "2026-12-12T09:00:00Z", "forever": false,
        })
    );
}

#[tokio::test]
async fn update_reservation_patches_the_named_one() {
    let server = Server::start(|_| json_response(StatusCode::OK, &reservation("lab"))).await;
    let request = ReservationUpdateRequest {
        remove_members: vec!["bob".into()],
        ..ReservationUpdateRequest::default()
    };

    let updated = server
        .client()
        .update_reservation("lab", &request)
        .await
        .unwrap();

    assert_eq!(updated, reservation("lab"));
    let seen = &server.seen()[0];
    assert_eq!(
        (seen.method.as_str(), seen.path.as_str()),
        ("PATCH", "/reservations/lab")
    );
    assert_eq!(
        seen.json(),
        json!({"forever": false, "add_members": [], "remove_members": ["bob"]})
    );
}

/// The update has nothing to return for a missing reservation, so the 404 stays an error.
#[tokio::test]
async fn update_of_a_missing_reservation_is_an_error() {
    let server = Server::start(|_| problem(StatusCode::NOT_FOUND, "No reservation 'x'.")).await;
    let request = ReservationUpdateRequest {
        cpus: Some(4),
        ..ReservationUpdateRequest::default()
    };

    let error = server
        .client()
        .update_reservation("x", &request)
        .await
        .unwrap_err();

    assert!(
        matches!(&error, ClientError::Api { status: 404, detail } if detail == "No reservation 'x'."),
        "{error:?}"
    );
}

#[tokio::test]
async fn release_reservation_deletes_and_takes_a_404_for_false() {
    let server = Server::start(|seen| {
        if seen.path == "/reservations/lab" {
            StatusCode::NO_CONTENT.into_response()
        } else {
            problem(StatusCode::NOT_FOUND, "Reservation not found.")
        }
    })
    .await;
    let client = server.client();

    assert!(client.release_reservation("lab").await.unwrap());
    assert!(!client.release_reservation("gone").await.unwrap());
    let seen = server.seen();
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.as_str()),
        ("DELETE", "/reservations/lab")
    );
    assert_eq!(
        (seen[1].method.as_str(), seen[1].path.as_str()),
        ("DELETE", "/reservations/gone")
    );
}

#[tokio::test]
async fn other_error_statuses_of_reservations_are_errors() {
    let server = Server::start(|_| problem(StatusCode::FORBIDDEN, "Admins only.")).await;
    let client = server.client();

    for error in [
        client.reservations().await.unwrap_err(),
        client.reservation("lab").await.unwrap_err(),
        client
            .create_reservation(&ReservationCreateRequest::default())
            .await
            .unwrap_err(),
        client.release_reservation("lab").await.unwrap_err(),
    ] {
        assert!(
            matches!(&error, ClientError::Api { status: 403, detail } if detail == "Admins only."),
            "{error:?}"
        );
    }
}

/// An empty name would reach the list, a dot segment would be resolved away.
#[tokio::test]
async fn empty_and_dot_reservation_names_never_reach_the_server() {
    let server = Server::start(|_| json_response(StatusCode::OK, &reservation("x"))).await;
    let client = server.client();

    assert_eq!(client.reservation("..").await.unwrap(), None);
    assert_eq!(client.reservation("").await.unwrap(), None);
    assert!(!client.release_reservation(".").await.unwrap());
    assert!(!client.release_reservation("").await.unwrap());
    let request = ReservationUpdateRequest {
        cpus: Some(4),
        ..ReservationUpdateRequest::default()
    };
    let error = client.update_reservation("..", &request).await.unwrap_err();
    assert!(
        matches!(error, ClientError::Api { status: 404, .. }),
        "{error:?}"
    );

    assert!(server.seen().is_empty());
}

// Paging

/// A server with `total` jobs that pages by the `limit` and `offset` it is asked for.
async fn paging_server(total: u64) -> Server {
    Server::start(move |seen| {
        let params = seen.params();
        let limit: u64 = params["limit"].parse().unwrap();
        let offset: u64 = params["offset"].parse().unwrap();
        let end = total.min(offset + limit);
        let jobs = (offset..end)
            .map(|i| job(&format!("job-{i}"), JobStatus::Done))
            .collect();
        json_response(StatusCode::OK, &page(jobs, total, offset))
    })
    .await
}

#[tokio::test]
async fn all_jobs_follows_pages() {
    let server = paging_server(2500).await;

    let jobs = server.client().all_jobs(&default_query()).await.unwrap();

    assert_eq!(jobs.len(), 2500);
    assert_eq!(jobs[0].id, "job-0");
    assert_eq!(jobs[2499].id, "job-2499");
    let seen = server.seen();
    let offsets: Vec<_> = seen.iter().map(|s| s.params()["offset"].clone()).collect();
    assert_eq!(offsets, ["0", "1000", "2000"]);
    assert!(seen.iter().all(|s| s.params()["limit"] == "1000"));
}

#[tokio::test]
async fn all_jobs_keeps_the_filters() {
    let server = paging_server(3).await;
    let query = JobListQuery {
        all_users: true,
        state: Some("done".into()),
        ..default_query()
    };

    server.client().all_jobs(&query).await.unwrap();

    let params = server.seen()[0].params();
    assert_eq!(params["all_users"], "true");
    assert_eq!(params["state"], "done");
}

#[tokio::test]
async fn all_jobs_stops_on_an_empty_page_when_total_is_too_big() {
    let server = Server::start(|seen| {
        let offset: u64 = seen.params()["offset"].parse().unwrap();
        let jobs = if offset == 0 {
            vec![job("only", JobStatus::Done)]
        } else {
            vec![]
        };
        json_response(StatusCode::OK, &page(jobs, 5000, offset))
    })
    .await;

    let jobs = server.client().all_jobs(&default_query()).await.unwrap();

    assert_eq!(jobs.len(), 1);
    assert_eq!(server.seen().len(), 2);
}

#[tokio::test]
async fn all_jobs_stops_on_an_always_empty_server() {
    let server = Server::start(|_| json_response(StatusCode::OK, &page(vec![], 9999, 0))).await;

    let jobs = server.client().all_jobs(&default_query()).await.unwrap();

    assert_eq!(jobs, []);
    assert_eq!(server.seen().len(), 1);
}

#[tokio::test]
async fn all_jobs_surfaces_an_error_on_a_later_page() {
    let server = Server::start(|seen| {
        if seen.params()["offset"] == "0" {
            let jobs = (0..1000)
                .map(|i| job(&format!("j{i}"), JobStatus::Done))
                .collect();
            json_response(StatusCode::OK, &page(jobs, 2000, 0))
        } else {
            problem(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error.")
        }
    })
    .await;

    let error = server
        .client()
        .all_jobs(&default_query())
        .await
        .unwrap_err();

    assert!(
        matches!(error, ClientError::Api { status: 500, .. }),
        "{error:?}"
    );
}

// Connection failures and TLS

#[tokio::test]
async fn connection_refused_is_connect_error() {
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    };
    let url = format!("http://{closed}");

    let error = Client::new(config(&url))
        .unwrap()
        .resources()
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Connect { .. }), "{error:?}");
    let message = error.to_string();
    assert!(
        message.starts_with(&format!("Cannot connect to the qjob API at {url}: ")),
        "{message}"
    );
}

#[tokio::test]
async fn unresolvable_host_is_connect_error() {
    let error = Client::new(config("http://qjob-no-such-host.invalid"))
        .unwrap()
        .health()
        .await
        .unwrap_err();

    assert!(matches!(error, ClientError::Connect { .. }), "{error:?}");
}

#[test]
fn a_url_that_is_not_http_is_rejected() {
    for url in ["ftp://x", "not a url", ""] {
        let error = Client::new(config(url)).unwrap_err();
        assert!(matches!(error, ClientError::Config(_)), "{url}: {error:?}");
    }
}

/// Serves `/health` over TLS 1.3 like the daemon does; returns the address and the task.
async fn tls_server(cert: &rcgen::CertifiedKey<rcgen::KeyPair>) -> (SocketAddr, JoinHandle<()>) {
    use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key)
        .unwrap();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(|| async { axum::Json(json!({"status": "ok"})) });
    let task = tokio::spawn(async move {
        let _ = axum_server::Server::<SocketAddr>::from_listener(listener)
            .acceptor(RustlsAcceptor::new(RustlsConfig::from_config(Arc::new(
                tls,
            ))))
            .serve(app.into_make_service())
            .await;
    });
    (addr, task)
}

#[tokio::test]
async fn https_with_private_ca() {
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let ca = tmp.path().join("ca.pem");
    fs::write(&ca, cert.cert.pem()).unwrap();
    let (addr, task) = tls_server(&cert).await;
    let url = format!("https://{addr}");

    let trusting = ClientConfig {
        ca_cert: Some(ca),
        ..config(&url)
    };
    Client::new(trusting).unwrap().health().await.unwrap();

    let error = Client::new(config(&url))
        .unwrap()
        .health()
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::Connect { .. }), "{error:?}");
    task.abort();
}

#[test]
fn an_unusable_ca_file_is_a_config_error_naming_it() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing.pem");
    let garbage = tmp.path().join("garbage.pem");
    fs::write(&garbage, "this is not PEM").unwrap();

    for path in [missing, garbage] {
        let config = ClientConfig {
            ca_cert: Some(path.clone()),
            ..config("https://x")
        };
        let error = Client::new(config).unwrap_err();
        assert!(matches!(error, ClientError::Config(_)), "{error:?}");
        assert!(
            error.to_string().contains(path.to_str().unwrap()),
            "{error}"
        );
    }
}

// Review fixes

#[test]
fn credentials_in_the_url_are_rejected_without_echo() {
    for url in [
        "https://user:pw@host",
        "https://user@host",
        "https://:pw@host",
    ] {
        let error = Client::new(config(url)).unwrap_err();
        assert!(matches!(error, ClientError::Config(_)), "{url}: {error:?}");
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(
                !text.contains("pw") && !text.contains("user:") && !text.contains("user@"),
                "{text}"
            );
        }
    }
}

#[test]
fn a_bad_url_is_not_echoed() {
    let error = Client::new(config("ftp://secret-host/x")).unwrap_err();
    assert!(!error.to_string().contains("secret-host"), "{error}");
    assert!(error.to_string().contains("QJOB_API_URL"), "{error}");
}

#[tokio::test]
async fn a_server_that_never_answers_times_out_as_connect() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let held = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            sockets.push(socket);
        }
    });
    let client = Client::with_timeout(config(&url), std::time::Duration::from_millis(150)).unwrap();

    let started = std::time::Instant::now();
    let error = client.resources().await.unwrap_err();

    assert!(matches!(error, ClientError::Connect { .. }), "{error:?}");
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    held.abort();
}

#[test]
fn an_empty_token_path_is_treated_as_unset() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/qjob");
    fs::create_dir_all(&dir).unwrap();
    write_token(&dir, "t");

    let config = ClientConfig::from_lookup(
        env(&[("QJOB_TOKEN_PATH", "")]),
        Some(home.path().to_owned()),
    )
    .unwrap();

    assert_eq!(config.token.as_deref(), Some("t"));
}

#[tokio::test]
async fn unauthorized_carries_the_problem_detail() {
    let server = Server::start(|_| problem(StatusCode::UNAUTHORIZED, "Invalid token.")).await;

    let error = server.client().resources().await.unwrap_err();

    assert!(
        matches!(&error, ClientError::Api { status: 401, detail } if detail == "Invalid token."),
        "{error:?}"
    );
}

#[tokio::test]
async fn resources_decode_the_fields() {
    let server = Server::start(|_| json_response(StatusCode::OK, &resources())).await;

    let got = server.client().resources().await.unwrap();

    assert_eq!(
        (got.total_cpus, got.total_gpus, got.total_mem_mb),
        (8, 4, 65536)
    );
    assert_eq!(got.gpu_ids, [0, 1, 2, 3]);
}
