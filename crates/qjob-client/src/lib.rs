//! HTTP client for the qjob API.
//!
//! [`Client`] wraps the daemon's REST endpoints; the command-line tool and the dashboard
//! reach the daemon only through it.

mod error;

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use qjob_api::auth::{TokenCreateRequest, TokenResponse, WhoAmIResponse};
use qjob_api::job::{
    DEFAULT_LOG_MAX_BYTES, JobListQuery, JobListResponse, JobLogQuery, JobLogResponse, JobResponse,
    JobSubmitRequest,
};
use qjob_api::reservation::{
    ReservationCreateRequest, ReservationListResponse, ReservationResponse,
    ReservationUpdateRequest,
};
use qjob_api::resource::{ResourceResponse, ResourceUpdateRequest};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url, redirect};
use serde::de::DeserializeOwned;

pub use error::ClientError;

/// API address used when `QJOB_API_URL` is not set.
pub const DEFAULT_API_URL: &str = "http://127.0.0.1:8000";
/// Time allowed for each phase of a request: connecting, waiting for the answer, each read.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Page size of [`Client::all_jobs`].
pub const PAGE_SIZE: u32 = 1000;

/// How to reach the daemon.
#[derive(Clone)]
pub struct ClientConfig {
    /// Base URL without a trailing slash.
    pub api_url: String,
    /// Bearer token; `None` when no token file was found or none is wanted.
    pub token: Option<String>,
    /// Where the token was looked for. With `token` unset, requests fail naming this file.
    pub token_path: Option<PathBuf>,
    /// PEM file of a private CA to trust in addition to the system roots.
    pub ca_cert: Option<PathBuf>,
}

impl fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientConfig")
            .field("api_url", &self.api_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("token_path", &self.token_path)
            .field("ca_cert", &self.ca_cert)
            .finish()
    }
}

impl ClientConfig {
    /// Reads `QJOB_API_URL`, `QJOB_TOKEN_PATH` (default `~/.config/qjob/token` under `home`)
    /// and `QJOB_CA_CERT` through `lookup`.
    ///
    /// A missing token file is not an error here: requests then fail with
    /// [`ClientError::Token`].
    ///
    /// # Errors
    ///
    /// [`ClientError::Token`] when the token file exists but cannot be read, or when neither
    /// `QJOB_TOKEN_PATH` nor a home directory is available.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<OsString>,
        home: Option<PathBuf>,
    ) -> Result<Self, ClientError> {
        let text = |name: &str| lookup(name).map(|v| v.to_string_lossy().into_owned());
        let api_url = text("QJOB_API_URL").unwrap_or_else(|| DEFAULT_API_URL.to_owned());
        let api_url = api_url.trim_end_matches('/').to_owned();
        let token_path = lookup("QJOB_TOKEN_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".config").join("qjob").join("token")))
            .ok_or_else(|| {
                ClientError::Token(
                    "Cannot find the home directory; set QJOB_TOKEN_PATH to the token file."
                        .to_owned(),
                )
            })?;
        let token = match fs::read_to_string(&token_path) {
            Ok(text) => Some(text.trim().to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => {
                return Err(ClientError::Token(format!(
                    "Cannot read the API token at {}: {e}",
                    token_path.display()
                )));
            }
        };
        let ca_cert = lookup("QJOB_CA_CERT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Ok(Self {
            api_url,
            token,
            token_path: Some(token_path),
            ca_cert,
        })
    }
}

/// How requests authenticate.
enum Auth {
    Anonymous,
    Bearer(String),
    /// No token was found; the message tells where to put one.
    Missing(String),
}

/// Client of the qjob REST API.
pub struct Client {
    http: reqwest::Client,
    base: String,
    auth: Auth,
    timeout: Duration,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let auth = match self.auth {
            Auth::Anonymous => "anonymous",
            Auth::Bearer(_) => "bearer <redacted>",
            Auth::Missing(_) => "missing token",
        };
        f.debug_struct("Client")
            .field("base", &self.base)
            .field("auth", &auth)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Builds a client; no connection is made yet.
    ///
    /// # Errors
    ///
    /// [`ClientError::Config`] for a URL that is not `http(s)`, a CA file that cannot be read
    /// or holds no certificate, or a token that cannot be a header value.
    pub fn new(config: ClientConfig) -> Result<Self, ClientError> {
        Self::with_timeout(config, TIMEOUT)
    }

    /// [`Client::new`] with another time limit per phase, such as a short one for shell
    /// completion.
    ///
    /// # Errors
    ///
    /// As [`Client::new`].
    pub fn with_timeout(config: ClientConfig, timeout: Duration) -> Result<Self, ClientError> {
        let base = config.api_url.trim_end_matches('/').to_owned();
        match Url::parse(&base) {
            Ok(url) if !url.username().is_empty() || url.password().is_some() => {
                return Err(ClientError::Config(
                    "The API URL (QJOB_API_URL) must not contain a user name or password; \
                     put the token in the token file."
                        .to_owned(),
                ));
            }
            Ok(url) if matches!(url.scheme(), "http" | "https") && url.has_host() => {}
            _ => {
                return Err(ClientError::Config(
                    "The API URL (QJOB_API_URL) is not an http:// or https:// URL.".to_owned(),
                ));
            }
        }
        let auth = match (config.token, &config.token_path) {
            (Some(token), _) => {
                if reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).is_err() {
                    return Err(ClientError::Config(
                        "The API token contains characters that cannot be sent in a header."
                            .to_owned(),
                    ));
                }
                Auth::Bearer(token)
            }
            (None, Some(path)) => Auth::Missing(format!(
                "No API token found at {}. Please ask your administrator for a token and save it \
                 to this file.",
                path.display()
            )),
            (None, None) => Auth::Anonymous,
        };
        let http = http_client(config.ca_cert.as_deref(), timeout)?;
        Ok(Self {
            http,
            base,
            auth,
            timeout,
        })
    }

    /// Checks that the daemon answers; needs no token.
    ///
    /// # Errors
    ///
    /// [`ClientError::Connect`] or [`ClientError::Api`].
    pub async fn health(&self) -> Result<(), ClientError> {
        let request = self.request(Method::GET, "/health", &[], false)?;
        self.send(request).await.map(drop)
    }

    /// Queues a job.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn submit(&self, req: &JobSubmitRequest) -> Result<JobResponse, ClientError> {
        let request = self.request(Method::POST, "/jobs", &[], true)?.json(req);
        decode(self.send(request).await?).await
    }

    /// Returns a job, or `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`] other than a 404.
    pub async fn job(&self, id: &str) -> Result<Option<JobResponse>, ClientError> {
        self.job_call(Method::GET, id).await
    }

    /// Returns one page of jobs.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn jobs(&self, query: &JobListQuery) -> Result<JobListResponse, ClientError> {
        let mut pairs = vec![
            ("limit", query.limit.to_string()),
            ("offset", query.offset.to_string()),
            ("sort", query.sort.clone()),
        ];
        if let Some(user) = &query.user {
            pairs.push(("user", user.clone()));
        }
        if query.all_users {
            pairs.push(("all_users", "true".to_owned()));
        }
        if let Some(state) = &query.state {
            pairs.push(("state", state.clone()));
        }
        if let Some(since) = &query.since {
            pairs.push(("since", since.to_string()));
        }
        let request = self.request(Method::GET, "/jobs", &pairs, true)?;
        decode(self.send(request).await?).await
    }

    /// Returns every matching job, [`PAGE_SIZE`] at a time.
    ///
    /// Starts at offset 0 whatever `query.offset` says. Stops when `total` is reached or a page
    /// comes back empty.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`] of a page request.
    pub async fn all_jobs(&self, query: &JobListQuery) -> Result<Vec<JobResponse>, ClientError> {
        let mut query = JobListQuery {
            limit: PAGE_SIZE,
            offset: 0,
            ..query.clone()
        };
        let mut jobs = Vec::new();
        loop {
            let page = self.jobs(&query).await?;
            let fetched = page.jobs.len() as u64;
            jobs.extend(page.jobs);
            query.offset += fetched;
            if fetched == 0 || query.offset >= page.total {
                return Ok(jobs);
            }
        }
    }

    /// Cancels a job; `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`] other than a 404.
    pub async fn cancel(&self, id: &str) -> Result<Option<JobResponse>, ClientError> {
        self.job_call(Method::DELETE, id).await
    }

    /// Returns the tail of a job's `stdout` or `stderr`.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn log(&self, id: &str, stream: &str) -> Result<String, ClientError> {
        let query = JobLogQuery {
            stream: stream.to_owned(),
            max_bytes: DEFAULT_LOG_MAX_BYTES,
        };
        self.log_tail(id, &query).await
    }

    /// [`Client::log`] with an explicit `max_bytes`.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn log_tail(&self, id: &str, query: &JobLogQuery) -> Result<String, ClientError> {
        let pairs = [
            ("stream", query.stream.clone()),
            ("max_bytes", query.max_bytes.to_string()),
        ];
        let path = format!("/jobs/{}/log", encode_segment(id));
        let request = self.request(Method::GET, &path, &pairs, true)?;
        let body: JobLogResponse = decode(self.send(request).await?).await?;
        Ok(body.content)
    }

    /// Returns the resource configuration and usage.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn resources(&self) -> Result<ResourceResponse, ClientError> {
        let request = self.request(Method::GET, "/resources", &[], true)?;
        decode(self.send(request).await?).await
    }

    /// Updates the resource configuration (administrators only).
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn set_resources(
        &self,
        req: &ResourceUpdateRequest,
    ) -> Result<ResourceResponse, ClientError> {
        let request = self
            .request(Method::PUT, "/resources", &[], true)?
            .json(req);
        decode(self.send(request).await?).await
    }

    /// Issues a token for `username` (administrators only).
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn create_token(&self, username: &str) -> Result<TokenResponse, ClientError> {
        let body = TokenCreateRequest {
            username: username.to_owned(),
        };
        let request = self
            .request(Method::POST, "/auth/token", &[], true)?
            .json(&body);
        decode(self.send(request).await?).await
    }

    /// Asks the daemon whom it takes the caller for; `None` from a daemon too old to tell.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`] other than a 404.
    pub async fn whoami(&self) -> Result<Option<WhoAmIResponse>, ClientError> {
        let request = self.request(Method::GET, "/auth/whoami", &[], true)?;
        match self.send(request).await {
            Ok(response) => decode(response).await.map(Some),
            Err(ClientError::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Returns every reservation with the settings that govern them.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn reservations(&self) -> Result<ReservationListResponse, ClientError> {
        let request = self.request(Method::GET, "/reservations", &[], true)?;
        decode(self.send(request).await?).await
    }

    /// Returns a reservation, or `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`] other than a 404.
    pub async fn reservation(
        &self,
        name: &str,
    ) -> Result<Option<ReservationResponse>, ClientError> {
        let Some(request) = self.reservation_request(Method::GET, name)? else {
            return Ok(None);
        };
        match self.send(request).await {
            Ok(response) => decode(response).await.map(Some),
            Err(ClientError::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Creates a reservation.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`].
    pub async fn create_reservation(
        &self,
        req: &ReservationCreateRequest,
    ) -> Result<ReservationResponse, ClientError> {
        let request = self
            .request(Method::POST, "/reservations", &[], true)?
            .json(req);
        decode(self.send(request).await?).await
    }

    /// Changes the fields of a reservation that `req` sets.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`], a 404 included.
    pub async fn update_reservation(
        &self,
        name: &str,
        req: &ReservationUpdateRequest,
    ) -> Result<ReservationResponse, ClientError> {
        let request = self
            .reservation_request(Method::PATCH, name)?
            .ok_or_else(|| ClientError::Api {
                status: 404,
                detail: error_detail(StatusCode::NOT_FOUND, &[]),
            })?
            .json(req);
        decode(self.send(request).await?).await
    }

    /// Releases a reservation; `false` when it does not exist.
    ///
    /// # Errors
    ///
    /// Any [`ClientError`] other than a 404.
    pub async fn release_reservation(&self, name: &str) -> Result<bool, ClientError> {
        let Some(request) = self.reservation_request(Method::DELETE, name)? else {
            return Ok(false);
        };
        match self.send(request).await {
            Ok(_) => Ok(true),
            Err(ClientError::Api { status: 404, .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A request on `/reservations/{name}`; `None` for a name no reservation can have.
    fn reservation_request(
        &self,
        method: Method,
        name: &str,
    ) -> Result<Option<RequestBuilder>, ClientError> {
        // An empty name would name the list; URL parsing would resolve a dot segment away.
        if matches!(name, "" | "." | "..") {
            return Ok(None);
        }
        let path = format!("/reservations/{}", encode_segment(name));
        self.request(method, &path, &[], true).map(Some)
    }

    /// `GET` or `DELETE` of one job; a 404 is `None`.
    async fn job_call(&self, method: Method, id: &str) -> Result<Option<JobResponse>, ClientError> {
        // A dot segment would be resolved away by URL parsing; no job has such an ID.
        if id == "." || id == ".." {
            return Ok(None);
        }
        let path = format!("/jobs/{}", encode_segment(id));
        let request = self.request(method, &path, &[], true)?;
        match self.send(request).await {
            Ok(response) => decode(response).await.map(Some),
            Err(ClientError::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        authenticated: bool,
    ) -> Result<RequestBuilder, ClientError> {
        let mut url = Url::parse(&format!("{}{path}", self.base))
            .map_err(|e| ClientError::Config(format!("Invalid request URL: {e}")))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self.http.request(method, url);
        if authenticated {
            match &self.auth {
                Auth::Anonymous => {}
                Auth::Bearer(token) => request = request.bearer_auth(token),
                Auth::Missing(message) => return Err(ClientError::Token(message.clone())),
            }
        }
        Ok(request)
    }

    /// Sends the request; a non-2xx answer becomes [`ClientError::Api`].
    async fn send(&self, request: RequestBuilder) -> Result<Response, ClientError> {
        let response = tokio::time::timeout(self.timeout, request.send())
            .await
            .map_err(|_| self.timed_out())?
            .map_err(|e| self.connect_error(&e))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let body = response.bytes().await.map_err(|e| self.connect_error(&e))?;
        Err(ClientError::Api {
            status: status.as_u16(),
            detail: error_detail(status, &body),
        })
    }

    fn timed_out(&self) -> ClientError {
        ClientError::Connect {
            url: self.base.clone(),
            reason: "the request timed out".to_owned(),
        }
    }

    fn connect_error(&self, error: &reqwest::Error) -> ClientError {
        let reason = if error.is_timeout() {
            "the request timed out".to_owned()
        } else {
            let mut cause: &dyn std::error::Error = error;
            while let Some(next) = cause.source() {
                cause = next;
            }
            cause.to_string()
        };
        ClientError::Connect {
            url: self.base.clone(),
            reason,
        }
    }
}

/// The `detail` of an error body, or the status text when the body has none.
fn error_detail(status: StatusCode, body: &[u8]) -> String {
    let detail = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| match v.get("detail")? {
            serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
            serde_json::Value::String(_) | serde_json::Value::Null => None,
            other => Some(other.to_string()),
        });
    detail.unwrap_or_else(|| {
        status
            .canonical_reason()
            .unwrap_or("Unknown error")
            .to_owned()
    })
}

async fn decode<T: DeserializeOwned>(response: Response) -> Result<T, ClientError> {
    let url = response.url().clone();
    let body = response
        .bytes()
        .await
        .map_err(|e| ClientError::Decode(e.to_string()))?;
    serde_json::from_slice(&body)
        .map_err(|e| ClientError::Decode(format!("Unexpected response from {}: {e}", url.path())))
}

/// Percent-encodes everything but unreserved characters, so an ID stays one path segment.
fn encode_segment(segment: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A reqwest client; `ca_cert` is trusted in addition to the system roots.
fn http_client(ca_cert: Option<&Path>, timeout: Duration) -> Result<reqwest::Client, ClientError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(timeout)
        .read_timeout(timeout)
        .redirect(redirect::Policy::none());
    if let Some(path) = ca_cert {
        builder = builder.tls_certs_merge(read_ca(path)?);
    }
    builder
        .build()
        .map_err(|e| ClientError::Config(format!("Cannot set up TLS: {e}")))
}

fn read_ca(path: &Path) -> Result<Vec<reqwest::Certificate>, ClientError> {
    let shown = path.display();
    let pem = fs::read(path)
        .map_err(|e| ClientError::Config(format!("Cannot read the CA certificate {shown}: {e}")))?;
    let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| {
        ClientError::Config(format!("The CA certificate {shown} is not valid PEM."))
    })?;
    if certs.is_empty() {
        return Err(ClientError::Config(format!(
            "The CA certificate {shown} holds no certificate."
        )));
    }
    Ok(certs)
}
