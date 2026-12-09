//! Runs the `qjob` binary for the user commands.
//!
//! Every run starts from an empty environment and names its API address, token file, home
//! directory and env file, so nothing can reach the default address or a `.env` of the checkout.

use std::io::ErrorKind;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use anstyle::AnsiColor;
use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A test sandbox: home directory, token file and a path for an env file that does not exist.
struct Sandbox {
    dir: TempDir,
}

impl Sandbox {
    /// A sandbox in a persistent location (under the build directory).
    fn new() -> Self {
        Self::in_dir(env!("CARGO_TARGET_TMPDIR"))
    }

    fn in_dir(parent: &str) -> Self {
        let dir = tempfile::tempdir_in(parent).unwrap();
        std::fs::write(dir.path().join("token"), "test-token\n").unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `qjob --env-file <missing> <args>` talking to `api_url`.
    fn run(&self, api_url: &str, args: &[&str]) -> Output {
        self.run_with_env_file(&self.path("no-such-env-file"), api_url, args)
    }

    fn run_with_env_file(&self, env_file: &Path, api_url: &str, args: &[&str]) -> Output {
        self.command(env_file, api_url, true, args)
            .output()
            .unwrap()
    }

    /// The command with an empty environment plus HOME, USER, the token file (when
    /// `token_in_env`) and the API URL (always: nothing may fall back to the default address).
    fn command(
        &self,
        env_file: &Path,
        api_url: &str,
        token_in_env: bool,
        args: &[&str],
    ) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_qjob"));
        command
            .env_clear()
            .env("HOME", self.dir.path())
            .env("USER", "alice")
            // Times print in the host's zone; the tests fix it.
            .env("TZ", "UTC")
            .current_dir(self.dir.path())
            .arg("--env-file")
            .arg(env_file)
            .args(args);
        if token_in_env {
            command.env("QJOB_TOKEN_PATH", self.path("token"));
        }
        command.env("QJOB_API_URL", api_url);
        command
    }
}

/// Log content with the job's own color sequences.
const ANSI_LOG: &str = "\x1b[31mred\x1b[0m\n";

/// A URL on which nothing listens, refused until the test process ends.
///
/// The port stays bound by a socket that never listens and is never closed: a connection to it
/// is refused, and no other test can bind it, as it could a port that was only released.
fn closed_url() -> String {
    // Without `SO_REUSEADDR`, which only listeners ask for.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    std::mem::forget(socket);
    url
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The cells of one row of a boxed table, trimmed; a border line is one cell.
fn cells(line: &str) -> Vec<&str> {
    line.trim_start_matches('│')
        .trim_end_matches('│')
        .split('│')
        .map(str::trim)
        .collect()
}

/// The value of the row labelled `label` in a `label │ value` view.
fn value(text: &str, label: &str) -> String {
    text.lines()
        .map(cells)
        .find(|c| c.first() == Some(&label) && c.len() > 1)
        .map_or_else(|| panic!("no {label} row in\n{text}"), |c| c[1].to_owned())
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// ----------------------------------------------------------------------------
// A canned API

type Requests = Arc<Mutex<Vec<String>>>;

/// A local server answering like the daemon; every request is recorded as
/// `METHOD /path?query body`.
struct Api {
    url: String,
    requests: Requests,
    auth: Requests,
}

/// What the canned server records.
#[derive(Clone, Default)]
struct Seen {
    requests: Requests,
    auth: Requests,
}

impl Api {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Seen::default();
        let (requests, auth) = (state.requests.clone(), state.auth.clone());
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let app = Router::new().fallback(answer).with_state(state);
                axum::serve(listener, app).await.unwrap();
            });
        });
        Self {
            url,
            requests,
            auth,
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

fn job(id: &str, status: &str) -> Value {
    json!({
        "id": id, "user": "alice", "name": "train", "status": status,
        "req_cpus": 4, "req_gpus": 1, "req_mem_mb": 16384, "priority": 50,
        "submitted_at": "2026-05-01T12:00:00Z", "started_at": null, "finished_at": null,
        "exit_code": null, "log_stdout": null, "log_stderr": null, "workdir": "/work",
    })
}

fn reservation(name: &str, owner: &str, members: &[&str]) -> Value {
    json!({
        "name": name, "owner": owner, "members": members, "gpu_ids": [2, 3],
        "cpu_ids": [16, 17, 18, 19], "mem_mb": 65536, "status": "active",
        "created_at": "2026-12-05T00:00:00Z", "activated_at": "2026-12-05T00:00:00Z",
        "expires_at": "2026-12-12T09:00:00Z", "duration_sec": null,
        "used_gpus": 0, "used_cpus": 0, "used_mem_mb": 0, "free_gpu_ids": [2, 3],
    })
}

/// The job a submission creates: one named `lab-job` goes to the active `lab`, one named
/// `waiting-job` to the pending `waiting`.
fn submitted(body: &str) -> Value {
    let mut job = job("a1b2c3d4e5f6", "queued");
    if body.contains(r#""lab-job""#) {
        job["reservation"] = "lab".into();
    } else if body.contains(r#""waiting-job""#) {
        job["reservation"] = "waiting".into();
        job["wait_reason"] = "reservation_pending".into();
    }
    job
}

/// 32 CPUs and GPUs 0-3; the reservations leave GPUs 0-1 and 28 CPUs to the shared pool.
fn resources() -> Value {
    json!({
        "total_cpus": 32, "total_gpus": 4, "total_mem_mb": 131_072, "max_walltime_sec": null,
        "gpu_ids": [0, 1, 2, 3], "used_cpus": 8, "used_gpus": 2, "used_mem_mb": 32768,
        "free_gpu_ids": [0, 2, 3], "max_contiguous_free_gpus": 2,
        "enforce_mem": true, "mem_enforced": true,
        "shared": {
            "cpus": 28, "gpu_ids": [0, 1], "mem_mb": 65536, "used_cpus": 8,
            "used_gpus": 1, "used_mem_mb": 32768, "free_gpu_ids": [0],
            "max_contiguous_free_gpus": 1,
        },
    })
}

async fn answer(
    State(seen): State<Seen>,
    headers: axum::http::HeaderMap,
    method: Method,
    uri: Uri,
    body: String,
) -> (StatusCode, axum::Json<Value>) {
    let authorization = headers
        .get("authorization")
        .map_or("", |v| v.to_str().unwrap_or(""));
    seen.auth.lock().unwrap().push(authorization.to_owned());
    seen.requests
        .lock()
        .unwrap()
        .push(format!("{method} {uri} {body}"));
    let segments: Vec<&str> = uri.path().trim_matches('/').split('/').collect();
    let (status, value) = match (method.as_str(), segments.as_slice()) {
        // The token says who asks: the sandbox's own is alice's.
        ("GET", ["auth", "whoami"]) => match authorization {
            "Bearer old-daemon-token" => (404, json!({"detail": "Not Found"})),
            "Bearer carol-token" => (200, json!({"username": "carol", "admin": true})),
            _ => (200, json!({"username": "alice", "admin": false})),
        },
        ("POST", ["jobs"]) => (200, submitted(&body)),
        // More than was asked for, as a daemon that does not know the `user` filter sends.
        ("GET", ["jobs"]) if uri.query().is_some_and(|q| q.contains("user=carol")) => {
            let mut jobs = vec![
                job("a1b2c3d4e5f6", "queued"),
                job("b2c3d4e5f6a1", "running"),
                job("c3d4e5f6a1b2", "done"),
            ];
            jobs[0]["user"] = "carol".into();
            jobs[2]["user"] = "carol".into();
            (
                200,
                json!({"jobs": jobs, "total": 3, "limit": 1000, "offset": 0}),
            )
        }
        ("GET", ["jobs"]) => {
            let jobs = vec![
                job("a1b2c3d4e5f6", "queued"),
                job("b2c3d4e5f6a1", "running"),
            ];
            (
                200,
                json!({"jobs": jobs, "total": 2, "limit": 100, "offset": 0}),
            )
        }
        ("GET" | "DELETE", ["jobs", "missing"]) => (404, json!({"detail": "Job not found."})),
        ("DELETE", ["jobs", "foreign"]) => (403, json!({"detail": "You do not own this job."})),
        ("DELETE", ["jobs", "finished"]) => (409, json!({"detail": "Job is already done."})),
        ("GET" | "DELETE", ["jobs", id]) => (200, job(id, "running")),
        ("GET", ["jobs", "broken", "log"]) => (400, json!({"detail": "Invalid stream."})),
        ("GET", ["jobs", "ansi", "log"]) => (
            200,
            json!({"job_id": "ansi", "stream": "stdout", "content": ANSI_LOG}),
        ),
        ("GET", ["jobs", _, "log"]) => {
            let stream = if uri.query().is_some_and(|q| q.contains("stderr")) {
                "stderr"
            } else {
                "stdout"
            };
            (
                200,
                json!({"job_id": "x", "stream": stream, "content": format!("{stream} text\nno newline")}),
            )
        }
        ("GET" | "PUT", ["resources"]) => (200, resources()),
        ("GET", ["reservations"]) if authorization == "Bearer old-daemon-token" => {
            (404, json!({"detail": "Not Found"}))
        }
        // alice is a member of bob's `lab`; carol is in no reservation.
        ("GET", ["reservations"]) => (
            200,
            json!({
                "reservations": [reservation("lab", "bob", &["alice"]), reservation("solo", "dave", &[])],
                "mode": "self", "max_gpus": null, "max_sec": null,
            }),
        ),
        (_, ["reservations", "missing"]) => {
            (404, json!({"detail": "Reservation 'missing' not found."}))
        }
        ("POST", ["reservations"]) if body.contains(r#""name":"taken""#) => (
            409,
            json!({"detail": "GPU 2 is held by reservation 'lab' (bob) until 2026-12-12 09:00."}),
        ),
        ("POST", ["reservations"]) => (201, reservation("lab", "alice", &[])),
        ("GET", ["reservations", "waiting"]) => {
            let mut pending = reservation("waiting", "alice", &[]);
            pending["status"] = "pending".into();
            pending["activated_at"] = Value::Null;
            pending["ready_by"] = "2026-12-06T04:59:30Z".into();
            (200, pending)
        }
        ("GET" | "PATCH", ["reservations", name]) => (200, reservation(name, "bob", &["alice"])),
        ("DELETE", ["reservations", _]) => (204, Value::Null),
        _ => (500, json!({"detail": "unexpected request"})),
    };
    (StatusCode::from_u16(status).unwrap(), axum::Json(value))
}

// ----------------------------------------------------------------------------
// Skeleton

#[test]
fn version() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&closed_url(), &["--version"]);
    assert_eq!(stdout(&output), "qjob 2.0.0\n");
    assert!(output.status.success());
}

#[test]
fn help_lists_the_commands_and_hides_internal() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&closed_url(), &["--help"]);
    assert!(output.status.success());
    let help = stdout(&output);
    let commands: Vec<&str> = help
        .lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| l.starts_with("  "))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    for name in [
        "submit",
        "status",
        "cancel",
        "log",
        "resources",
        "dash",
        "admin",
        "completions",
    ] {
        assert!(commands.contains(&name), "{name} missing from {commands:?}");
    }
    assert!(!commands.contains(&"internal"), "{commands:?}");
}

#[test]
fn unknown_command_is_a_usage_error() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&closed_url(), &["frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
}

/// Standard output is a pipe here, so the dashboard must refuse at once.
#[test]
fn dash_needs_a_terminal() {
    let sandbox = Sandbox::new();
    let mut command = sandbox.command(
        &sandbox.path("no-such-env-file"),
        &closed_url(),
        true,
        &["dash"],
    );
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("qjob dash did not end without a terminal");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let output = child.wait_with_output().unwrap();
    assert_eq!(status.code(), Some(1));
    assert_eq!(stderr(&output), "error: qjob dash needs a terminal.\n");
    assert_eq!(stdout(&output), "");
}

#[test]
fn completions_print_a_hook_without_reading_the_env_file() {
    let sandbox = Sandbox::new();
    let broken = sandbox.path("broken.env");
    std::fs::write(&broken, "this is not valid\n").unwrap();
    for shell in ["bash", "zsh", "fish"] {
        let output = sandbox.run_with_env_file(&broken, &closed_url(), &["completions", shell]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{shell}: {}",
            stderr(&output)
        );
        let script = stdout(&output);
        assert!(
            script.contains("QJOB_COMPLETE") && script.contains(env!("CARGO_BIN_EXE_qjob")),
            "{shell}: {script}"
        );
    }
    let output = sandbox.run(&closed_url(), &["completions", "powershell"]);
    assert_eq!(output.status.code(), Some(2));
}

/// `qjob` asked, as the fish hook asks it, for the candidates of the last of `words`.
///
/// The environment has the user, home and token file but no API URL.
fn completion(sandbox: &Sandbox, words: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_qjob"));
    command
        .env_clear()
        .env("HOME", sandbox.dir.path())
        .env("USER", "alice")
        .env("QJOB_TOKEN_PATH", sandbox.path("token"))
        .env("QJOB_COMPLETE", "fish")
        .current_dir(sandbox.dir.path())
        .arg("--")
        .args(words);
    command
}

#[test]
fn tab_offers_the_ids_of_own_jobs_with_their_name_and_state() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = completion(&sandbox, &["qjob", "status", ""])
        .env("QJOB_API_URL", &api.url)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    let out = stdout(&output);
    // Newest first, as the daemon sends them; the options of `status` follow.
    assert!(
        out.starts_with("a1b2c3d4e5f6\ttrain (queued)\nb2c3d4e5f6a1\ttrain (running)\n--"),
        "{out}"
    );
    let output = completion(&sandbox, &["qjob", "log", "-e", "b2"])
        .env("QJOB_API_URL", &api.url)
        .output()
        .unwrap();
    assert_eq!(stdout(&output), "b2c3d4e5f6a1\ttrain (running)\n");
    assert_eq!(
        api.requests(),
        ["GET /jobs?limit=1000&offset=0&sort=submitted&user=alice "; 2]
    );
}

#[test]
fn tab_offers_only_queued_and_running_jobs_to_cancel() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = completion(&sandbox, &["qjob", "cancel", "a1b2c3d4e5f6", ""])
        .env("QJOB_API_URL", &api.url)
        .output()
        .unwrap();
    assert!(
        stdout(&output).contains("b2c3d4e5f6a1\t"),
        "{}",
        stdout(&output)
    );
    assert_eq!(
        api.requests(),
        ["GET /jobs?limit=1000&offset=0&sort=submitted&user=alice&state=queued%2Crunning "]
    );
}

#[test]
fn tab_reads_the_env_file_named_on_the_line() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let env_file = sandbox.path("api.env");
    std::fs::write(&env_file, format!("QJOB_API_URL={}\n", api.url)).unwrap();
    let words = [
        "qjob",
        "--env-file",
        env_file.to_str().unwrap(),
        "status",
        "a1",
    ];
    let output = completion(&sandbox, &words).output().unwrap();
    assert_eq!(stdout(&output), "a1b2c3d4e5f6\ttrain (queued)\n");
}

#[test]
fn tab_without_a_daemon_offers_nothing_and_says_nothing() {
    let sandbox = Sandbox::new();
    let output = completion(&sandbox, &["qjob", "status", "a"])
        .env("QJOB_API_URL", closed_url())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        (stdout(&output), stderr(&output)),
        (String::new(), String::new())
    );
}

/// The hook that `qjob completions bash` prints, run by bash itself.
#[test]
fn bash_hook_completes_job_ids() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let script = r#"
        source <("$QJOB" completions bash)
        COMP_WORDS=(qjob status b2); COMP_CWORD=2
        _clap_complete_qjob qjob b2 status
        printf '%s\n' "${COMPREPLY[@]}"
    "#;
    let output = Command::new("bash")
        .env_clear()
        .env("HOME", sandbox.dir.path())
        .env("USER", "alice")
        .env("QJOB_TOKEN_PATH", sandbox.path("token"))
        .env("QJOB_API_URL", &api.url)
        .env("QJOB", env!("CARGO_BIN_EXE_qjob"))
        .current_dir(sandbox.dir.path())
        .args(["--norc", "--noprofile", "-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "b2c3d4e5f6a1\n");
}

/// Only `--help` is ever run for the commands that change the system.
#[test]
fn service_commands_document_themselves() {
    let sandbox = Sandbox::new();
    for (command, needle) in [
        (&["admin", "install", "--help"][..], "--no-logind-config"),
        (&["admin", "uninstall", "--help"][..], "--yes"),
        (&["admin", "up", "--help"][..], "systemd"),
        (
            &["admin", "down", "--help"][..],
            "terminates ALL running jobs",
        ),
    ] {
        let output = sandbox.run(&closed_url(), command);
        assert_eq!(output.status.code(), Some(0), "{command:?}");
        assert!(stdout(&output).contains(needle), "{command:?}");
    }
}

// ----------------------------------------------------------------------------
// Settings

/// The closed address refuses connections, and even a listener that asks to reuse the address
/// cannot take its port.
#[test]
fn the_closed_address_stays_refused() {
    let url = closed_url();
    let addr = url.strip_prefix("http://").unwrap();
    let connect = || TcpStream::connect(addr).unwrap_err().kind();
    assert_eq!(connect(), ErrorKind::ConnectionRefused);
    assert_eq!(
        TcpListener::bind(addr).unwrap_err().kind(),
        ErrorKind::AddrInUse
    );
    assert_eq!(connect(), ErrorKind::ConnectionRefused);
}

#[test]
fn status_without_a_daemon_names_the_url() {
    let sandbox = Sandbox::new();
    let url = closed_url();
    let output = sandbox.run(&url, &["status"]);
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(
        message.starts_with("error: Cannot connect to the qjob API at "),
        "{message}"
    );
    assert!(message.contains(&url), "{message}");
}

#[test]
fn a_setting_given_only_in_the_env_file_is_used() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    std::fs::write(sandbox.path("file-token"), "token-from-file\n").unwrap();
    let token_path = sandbox.path("file-token");
    std::fs::write(
        sandbox.path("env"),
        format!("QJOB_TOKEN_PATH={}\n", token_path.display()),
    )
    .unwrap();
    let output = sandbox
        .command(&sandbox.path("env"), &api.url, false, &["status"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(*api.auth.lock().unwrap(), ["Bearer token-from-file"]);
}

#[test]
fn a_setting_in_both_places_comes_from_the_process_environment() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    std::fs::write(sandbox.path("file-token"), "token-from-file\n").unwrap();
    let token_path = sandbox.path("file-token");
    std::fs::write(
        sandbox.path("env"),
        format!("QJOB_TOKEN_PATH={}\n", token_path.display()),
    )
    .unwrap();
    // The process environment names the sandbox's own token file ("test-token").
    let output = sandbox.run_with_env_file(&sandbox.path("env"), &api.url, &["status"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(*api.auth.lock().unwrap(), ["Bearer test-token"]);
}

#[test]
fn internal_commands_do_not_read_the_env_file() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path("env"), "not a setting\n").unwrap();
    let missing = sandbox.path("no-such-job-dir");
    let output = sandbox
        .command(
            &sandbox.path("env"),
            &closed_url(),
            true,
            &["internal", "supervise", missing.to_str().unwrap()],
        )
        .output()
        .unwrap();
    assert!(
        !stderr(&output).contains("Cannot parse"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn value_options_accept_values_that_start_with_a_dash() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let cases: [(&[&str], &str); 2] = [
        (
            &["status", "--limit", "-4"],
            "error: --limit must be greater than 0.\n",
        ),
        (
            &["status", "--since", "-1h"],
            "error: relative since filter must be a positive duration.\n",
        ),
    ];
    for (args, message) in cases {
        let output = sandbox.run(&api.url, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stderr(&output), message, "{args:?}");
    }
    std::fs::write(sandbox.path("job.sh"), "echo hi\n").unwrap();
    let output = sandbox.run(&api.url, &["submit", "job.sh", "--cpus", "-1"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "error: --cpus must be > 0, got -1\n");
    assert_eq!(api.requests().len(), 0);
}

#[test]
fn the_process_environment_beats_the_env_file() {
    let sandbox = Sandbox::new();
    let (from_file, from_process) = (closed_url(), closed_url());
    std::fs::write(sandbox.path("env"), format!("QJOB_API_URL={from_file}\n")).unwrap();
    let output = sandbox.run_with_env_file(&sandbox.path("env"), &from_process, &["status"]);
    let message = stderr(&output);
    assert!(message.contains(&from_process), "{message}");
    assert!(!message.contains(&from_file), "{message}");
}

#[test]
fn a_broken_env_file_is_an_error_that_does_not_show_the_line() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path("env"), "A=1\nSECRET=hunter2 x\n").unwrap();
    let output = sandbox.run_with_env_file(&sandbox.path("env"), &closed_url(), &["status"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        format!(
            "error: Cannot parse line 2 of {}.\n",
            sandbox.path("env").display()
        )
    );
}

#[test]
fn a_broken_default_env_file_is_a_warning_and_its_other_lines_are_used() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    std::fs::write(sandbox.path("file-token"), "token-from-file\n").unwrap();
    let token_path = sandbox.path("file-token");
    let env = format!(
        "SECRET=hunter2 x\nQJOB_TOKEN_PATH={}\n",
        token_path.display()
    );
    std::fs::write(sandbox.path(".env"), env).unwrap();
    // No --env-file: `.env` of the working directory, the sandbox.
    let mut command = Command::new(env!("CARGO_BIN_EXE_qjob"));
    let output = command
        .env_clear()
        .env("HOME", sandbox.path("home"))
        .env("USER", "alice")
        .env("QJOB_API_URL", &api.url)
        .current_dir(sandbox.dir.path())
        .arg("status")
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        "warning: cannot parse line 1 of .env; the line is ignored.\n"
    );
    assert_eq!(*api.auth.lock().unwrap(), ["Bearer token-from-file"]);
}

#[test]
fn a_missing_token_names_the_file() {
    let sandbox = Sandbox::new();
    std::fs::remove_file(sandbox.path("token")).unwrap();
    let output = sandbox.run(&closed_url(), &["status"]);
    let message = stderr(&output);
    assert!(
        message.starts_with("error: No API token found at "),
        "{message}"
    );
}

// ----------------------------------------------------------------------------
// Argument checks, made before any request

#[test]
fn status_and_cancel_reject_bad_combinations() {
    let sandbox = Sandbox::new();
    let cases: [(&[&str], &str); 6] = [
        (
            &["status", "--all-users", "--user", "bob"],
            "--all-users and --user cannot be combined.",
        ),
        (
            &["status", "--all", "--limit", "5"],
            "--all and --limit cannot be combined.",
        ),
        (
            &["status", "--limit", "0"],
            "--limit must be greater than 0.",
        ),
        (&["status", "--limit", "1001"], "--limit must be <= 1000."),
        (
            &["cancel", "--all", "abc"],
            "--all cannot be combined with explicit job IDs.",
        ),
        (&["cancel"], "specify at least one JOB_ID or use --all."),
    ];
    for (args, message) in cases {
        let output = sandbox.run(&closed_url(), args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stderr(&output), format!("error: {message}\n"), "{args:?}");
    }
}

#[test]
fn status_rejects_bad_filters() {
    let sandbox = Sandbox::new();
    let cases: [(&[&str], &str); 3] = [
        (&["status", "--state", "bogus"], "Invalid state 'bogus'."),
        (
            &["status", "--since", "yesterday"],
            "since filter must be a duration",
        ),
        (&["status", "--sort", "size"], "Invalid sort 'size'."),
    ];
    for (args, message) in cases {
        let output = sandbox.run(&closed_url(), args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&output).starts_with(&format!("error: {message}")),
            "{}",
            stderr(&output)
        );
    }
}

#[test]
fn submit_of_a_missing_script_makes_no_request() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["submit", "no-such-script.sh"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: Script not found: no-such-script.sh\n"
    );
    assert_eq!(api.requests().len(), 0);
}

#[test]
fn submit_of_a_bad_directive_makes_no_request() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    std::fs::write(sandbox.path("job.sh"), "#!/bin/sh\n#QJOB --cpus abc\n").unwrap();
    let output = sandbox.run(&api.url, &["submit", "job.sh"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: --cpus must be an integer, got 'abc'\n"
    );
    assert_eq!(api.requests().len(), 0);
}

// ----------------------------------------------------------------------------
// Commands against a canned API

#[test]
fn submit_sends_the_absolute_path_workdir_and_overrides() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let persistent = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let script = persistent.path().join("job.sh");
    std::fs::write(&script, "#!/bin/sh\n#QJOB --cpus 2\necho hi\n").unwrap();
    let output = sandbox.run(
        &api.url,
        &[
            "submit",
            script.to_str().unwrap(),
            "--name",
            "demo",
            "--priority",
            "high",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let out = stdout(&output);
    assert!(out.starts_with("Submitted job a1b2c3d4e5f6\n╭"), "{out}");
    assert!(out.contains("queued"), "{out}");

    let requests = api.requests();
    assert_eq!(requests.len(), 1);
    let (head, body) = requests[0].split_once(' ').unwrap();
    assert_eq!(head, "POST");
    let body: Value = serde_json::from_str(body.split_once(' ').unwrap().1).unwrap();
    assert_eq!(
        body["script_path"],
        script.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        body["workdir"],
        sandbox.dir.path().canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        body["overrides"],
        json!(["--name", "demo", "--priority", "high"])
    );
}

#[test]
fn submit_warns_about_a_script_in_a_temporary_directory_and_continues() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let volatile = tempfile::tempdir_in("/tmp").unwrap();
    let script = volatile.path().join("job.sh");
    std::fs::write(&script, "echo hi\n").unwrap();
    let output = sandbox.run(&api.url, &["submit", script.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        format!(
            "warning: {} is under /tmp, which may be cleaned up when your session ends.\n\
             Job scripts, logs and working files should live in a persistent directory.\n",
            script.canonicalize().unwrap().display()
        )
    );
    assert_eq!(api.requests().len(), 1);
}

#[test]
fn submit_warns_about_a_working_directory_in_a_temporary_directory() {
    let sandbox = Sandbox::in_dir("/tmp");
    let api = Api::start();
    let persistent = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let script = persistent.path().join("job.sh");
    std::fs::write(&script, "echo hi\n").unwrap();
    let output = sandbox.run(&api.url, &["submit", script.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    let workdir = sandbox.dir.path().canonicalize().unwrap();
    assert!(
        stderr(&output).starts_with(&format!("warning: {} is under /tmp,", workdir.display())),
        "{}",
        stderr(&output)
    );
    assert_eq!(api.requests().len(), 1);
}

#[test]
fn submit_names_the_reservation_of_the_job() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    std::fs::write(sandbox.path("job.sh"), "echo hi\n").unwrap();
    let output = sandbox.run(&api.url, &["submit", "job.sh", "--name", "lab-job"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let out = stdout(&output);
    assert!(
        out.starts_with("Submitted job a1b2c3d4e5f6\nReservation: lab\n╭"),
        "{out}"
    );
    assert_eq!(api.requests().len(), 1);
}

#[test]
fn submit_into_a_pending_reservation_says_when_it_should_be_ready() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    std::fs::write(sandbox.path("job.sh"), "echo hi\n").unwrap();
    let output = sandbox.run(&api.url, &["submit", "job.sh", "--name", "waiting-job"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let out = stdout(&output);
    assert!(
        out.starts_with(
            "Submitted job a1b2c3d4e5f6\n\
             Reservation: waiting (pending, ready by 2026-12-06 05:00+00:00 at the latest)\n╭"
        ),
        "{out}"
    );
    let requests = api.requests();
    assert!(requests[0].starts_with("POST /jobs "), "{requests:?}");
    assert_eq!(requests[1..], ["GET /reservations/waiting "]);
}

/// Whose jobs the user's own are is the daemon's answer: `$USER` is not sent.
#[test]
fn status_asks_for_ones_own_jobs_without_naming_a_user() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["status"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let out = stdout(&output);
    assert!(out.starts_with('╭'), "{out}");
    assert!(out.lines().nth(1).unwrap().starts_with("│ ID "), "{out}");
    assert!(
        out.contains("a1b2c3d4e5f6") && out.contains("b2c3d4e5f6a1"),
        "{out}"
    );
    assert!(!out.contains("..."), "{out}");
    assert_eq!(
        api.requests(),
        ["GET /jobs?limit=21&offset=0&sort=submitted "]
    );
}

#[test]
fn status_names_the_user_given_with_the_option() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["status", "--user", "bob"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        api.requests(),
        ["GET /jobs?limit=21&offset=0&sort=submitted&user=bob "]
    );
}

#[test]
fn status_marks_a_truncated_list() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(
        &api.url,
        &["status", "-n", "1", "--all-users", "-s", "queued,running"],
    );
    let out = stdout(&output);
    assert!(out.ends_with("...\n"), "{out}");
    assert!(
        out.contains("a1b2c3d4e5f6") && !out.contains("b2c3d4e5f6a1"),
        "{out}"
    );
    let request = &api.requests()[0];
    for part in ["limit=2", "all_users=true", "state=queued%2Crunning"] {
        assert!(request.contains(part), "{request}");
    }
    assert!(!request.contains("user=alice"), "{request}");
}

#[test]
fn status_of_one_job_and_of_a_missing_one() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["status", "abc"]);
    assert_eq!(value(&stdout(&output), "ID"), "abc");
    let output = sandbox.run(&api.url, &["status", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "error: Job 'missing' not found.\n");
}

#[test]
fn cancel_reports_each_job() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["cancel", "one", "two"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Cancelled job one\nCancelled job two\n");
}

#[test]
fn cancel_shows_the_bare_detail_of_a_refusal_and_keeps_going() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["cancel", "foreign", "finished", "ok"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "Cancelled job ok\n");
    assert_eq!(
        stderr(&output),
        "error: You do not own this job.\nerror: Job is already done.\n"
    );
}

#[test]
fn cancel_checks_every_id_before_cancelling() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["cancel", "one", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "error: Job 'missing' not found.\n");
    assert!(
        api.requests().iter().all(|r| !r.starts_with("DELETE")),
        "{:?}",
        api.requests()
    );
}

/// `--all` is the caller's own jobs: the daemon says who the caller is (here carol, while
/// `$USER` is alice), and a job of someone else is left alone even when the daemon lists it.
#[test]
fn cancel_all_takes_only_the_jobs_of_who_the_daemon_says_asks() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path("token"), "carol-token\n").unwrap();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["cancel", "--all"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Cancelled job a1b2c3d4e5f6\n");
    assert_eq!(
        api.requests(),
        [
            "GET /auth/whoami ",
            "GET /jobs?limit=1000&offset=0&sort=submitted&user=carol ",
            "GET /jobs/a1b2c3d4e5f6 ",
            "DELETE /jobs/a1b2c3d4e5f6 ",
        ]
    );
}

/// Without the daemon's word on who asks, `--all` could reach other users' jobs.
#[test]
fn cancel_all_refuses_a_daemon_that_cannot_tell_who_asks() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path("token"), "old-daemon-token\n").unwrap();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["cancel", "--all"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: The daemon cannot tell who you are, so --all is not safe: it is older than \
         this qjob. Restart it, or name the job IDs.\n"
    );
    assert_eq!(api.requests(), ["GET /auth/whoami "]);
}

#[test]
fn log_prints_the_content_as_it_is() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["log", "abc"]);
    assert_eq!(stdout(&output), "stdout text\nno newline");
    let output = sandbox.run(&api.url, &["log", "abc", "-e"]);
    assert_eq!(stdout(&output), "stderr text\nno newline");
    assert!(
        api.requests()[1].contains("stream=stderr"),
        "{:?}",
        api.requests()
    );
}

#[test]
fn log_shows_the_bare_detail_of_a_bad_request() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["log", "broken"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "error: Invalid stream.\n");
}

#[test]
fn resources_prints_the_view() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["resources"]);
    let out = stdout(&output);
    assert!(
        out.lines().nth(1).unwrap().starts_with("│ RESOURCE "),
        "{out}"
    );
    assert_eq!(value(&out, "Free GPU IDs"), "0,2,3", "{out}");
    assert!(out.contains("│ Memory limit"), "{out}");
    assert!(!out.contains('\x1b'), "{out}");
}

#[test]
fn resources_shows_the_shared_pool_and_each_reservation() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["resources"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let out = stdout(&output);
    let lines: Vec<&str> = out.lines().collect();
    let at = lines.iter().position(|l| l.starts_with("│ SCOPE")).unwrap();
    assert_eq!(lines[at - 2], "", "{out}");
    assert_eq!(cells(lines[at]), ["SCOPE", "GPUS", "CPUS", "MEM", "USED"]);
    let rows: Vec<Vec<&str>> = lines[at + 2..lines.len() - 1]
        .iter()
        .map(|l| cells(l))
        .collect();
    assert_eq!(
        rows,
        [
            [
                "shared",
                "0-1",
                "0-15,20-31",
                "64G",
                "GPU 1/2, CPU 8/28, 32G/64G"
            ],
            ["lab", "2-3", "16-19", "64G", "GPU 0/2, CPU 0/4, 0G/64G"],
            ["solo", "2-3", "16-19", "64G", "GPU 0/2, CPU 0/4, 0G/64G"],
        ],
        "{out}"
    );
    assert!(lines[lines.len() - 1].starts_with('╰'), "{out}");
    assert_eq!(api.requests(), ["GET /resources ", "GET /reservations "]);
}

/// A daemon older than reservations answers 404 for them: the view is the one it always was.
#[test]
fn resources_from_an_older_daemon_are_shown_as_before() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let reserved = stdout(&sandbox.run(&api.url, &["resources"]));
    std::fs::write(sandbox.path("token"), "old-daemon-token\n").unwrap();
    let output = sandbox.run(&api.url, &["resources"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    // Everything before the box of the scopes, which starts after a blank line.
    let scope = reserved.find("│ SCOPE").unwrap();
    let before = &reserved[..reserved[..scope].rfind("\n\n").unwrap()];
    assert_eq!(stdout(&output), format!("{before}\n"));
}

#[test]
fn errors_have_a_styled_prefix_and_a_plain_body_when_colors_are_forced() {
    let sandbox = Sandbox::new();
    let mut command = sandbox.command(
        &sandbox.path("no-such-env-file"),
        &closed_url(),
        true,
        &["status", "--limit", "0"],
    );
    let output = command.env("CLICOLOR_FORCE", "1").output().unwrap();
    assert_eq!(
        stderr(&output),
        format!(
            "{ERROR}error:{ERROR:#} --limit must be greater than 0.\n",
            ERROR = AnsiColor::Red.on_default().bold()
        )
    );
}

/// The host's zone, with its daylight-saving rules, decides how times print.
#[test]
fn times_are_shown_in_the_zone_of_the_host() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let detail = |tz: &str| {
        let mut command = sandbox.command(
            &sandbox.path("no-such-env-file"),
            &api.url,
            true,
            &["status", "abc"],
        );
        let output = command.env("TZ", tz).output().unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        stdout(&output)
    };
    assert_eq!(
        value(&detail("UTC"), "Submitted"),
        "2026-05-01 12:00:00+00:00"
    );
    assert_eq!(
        value(&detail("JST-9"), "Submitted"),
        "2026-05-01 21:00:00+09:00"
    );
    assert_eq!(
        value(&detail("Asia/Tokyo"), "Submitted"),
        "2026-05-01 21:00:00+09:00"
    );
    // 1 May is in New York's summer time: EDT, four hours behind UTC, not EST's five.
    for zone in ["America/New_York", "EST5EDT,M3.2.0,M11.1.0"] {
        assert_eq!(
            value(&detail(zone), "Submitted"),
            "2026-05-01 08:00:00-04:00",
            "{zone}"
        );
    }
}

#[test]
fn tables_are_colored_when_colors_are_forced() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let mut command = sandbox.command(
        &sandbox.path("no-such-env-file"),
        &api.url,
        true,
        &["status"],
    );
    let output = command.env("CLICOLOR_FORCE", "1").output().unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    let queued = AnsiColor::Yellow.on_default();
    assert!(
        stdout(&output).contains(&format!("{queued}queued{queued:#}")),
        "{}",
        stdout(&output)
    );
}

#[test]
fn nothing_is_colored_without_a_terminal_or_the_variable() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&closed_url(), &["status", "--limit", "0"]);
    assert!(!stderr(&output).contains('\x1b'));
    let help = sandbox.run(&closed_url(), &["submit", "--help"]);
    assert!(!stdout(&help).contains('\x1b'));
}

#[test]
fn help_is_colored_when_colors_are_forced() {
    let sandbox = Sandbox::new();
    for args in [
        &["--help"][..],
        &["submit", "--help"],
        &["admin", "install", "--help"],
    ] {
        let mut command = sandbox.command(&sandbox.path("env"), &closed_url(), true, args);
        let output = command.env("CLICOLOR_FORCE", "1").output().unwrap();
        assert!(stdout(&output).contains("\x1b["), "{args:?}");
    }
}

#[test]
fn log_passes_the_ansi_sequences_of_the_job_through() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["log", "ansi"]);
    assert_eq!(stdout(&output), ANSI_LOG);
}

// ----------------------------------------------------------------------------
// Reservations

/// The first word of each line of the `Commands:` section of a help text.
fn listed_commands(help: &str) -> Vec<String> {
    help.lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| l.starts_with("  "))
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

/// The JSON body of a recorded `METHOD /path body` request.
fn body_of(request: &str) -> Value {
    serde_json::from_str(request.splitn(3, ' ').nth(2).unwrap()).unwrap()
}

#[test]
fn help_lists_the_reservation_commands() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&closed_url(), &["--help"]);
    assert!(output.status.success());
    let top = listed_commands(&stdout(&output));
    assert!(top.contains(&"reservation".to_owned()), "{top:?}");

    let output = sandbox.run(&closed_url(), &["reservation", "--help"]);
    assert!(output.status.success());
    assert_eq!(
        listed_commands(&stdout(&output)),
        [
            "create", "list", "show", "update", "leave", "release", "help"
        ]
    );
}

/// The shape of the commands is the parser's: a usage error and no request.
#[test]
fn reservation_arguments_are_checked_by_the_parser() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let cases: [(&[&str], &str); 7] = [
        (
            &[
                "reservation",
                "create",
                "--gpu-ids",
                "0",
                "--gpus",
                "1",
                "--forever",
            ],
            "cannot be used with",
        ),
        (
            &["reservation", "create", "--for", "3d"],
            "required arguments were not provided",
        ),
        (
            &["reservation", "create", "--gpus", "1"],
            "required arguments were not provided",
        ),
        (
            &[
                "reservation",
                "create",
                "--gpus",
                "1",
                "--for",
                "3d",
                "--forever",
            ],
            "cannot be used with",
        ),
        (
            &["reservation", "update", "lab", "--gpus", "2"],
            "unexpected argument '--gpus'",
        ),
        (
            &[
                "reservation",
                "update",
                "lab",
                "--until",
                "2026-12-12",
                "--for",
                "3d",
            ],
            "cannot be used with",
        ),
        (
            &["reservation", "leave", "lab"],
            "unexpected argument 'lab'",
        ),
    ];
    for (args, message) in cases {
        let output = sandbox.run(&api.url, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            stderr(&output).contains(message),
            "{args:?}: {}",
            stderr(&output)
        );
    }
    assert_eq!(api.requests(), Vec::<String>::new());
}

#[test]
fn reservation_values_are_checked_before_any_request() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let cases: [(&[&str], &str); 6] = [
        (
            &["reservation", "create", "--gpus", "2", "--for", "1.5h"],
            "Invalid duration '1.5h': use whole numbers of days, hours and minutes such as 3d, \
             12h, 90m or 1d12h.",
        ),
        (
            &["reservation", "create", "--gpus", "2", "--until", "soon"],
            "Invalid time 'soon': use a date or a date-time such as 2026-12-12, \
             2026-12-12T18:00 or 2026-12-12T18:00Z.",
        ),
        (
            &["reservation", "create", "--gpu-ids", "1,1", "--forever"],
            "GPU IDs must not contain duplicates.",
        ),
        (
            &["reservation", "create", "--gpus", "0", "--forever"],
            "gpus must be greater than 0.",
        ),
        (
            &["reservation", "update", "lab"],
            "specify at least one of --gpu-ids, --cpus, --mem, --until, --for, --forever, \
             --add-member, --remove-member.",
        ),
        (
            &["reservation", "update", "lab", "--mem", "lots"],
            "Invalid --mem value: 'lots'  (e.g. 8G, 512M, 2048)",
        ),
    ];
    for (args, message) in cases {
        let output = sandbox.run(&api.url, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stderr(&output), format!("error: {message}\n"), "{args:?}");
    }
    assert_eq!(api.requests(), Vec::<String>::new());
}

#[test]
fn reservation_list_prints_the_table() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["reservation", "list"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let lines: Vec<String> = stdout(&output).lines().map(str::to_owned).collect();
    assert_eq!(
        cells(&lines[1])[..3],
        ["NAME", "OWNER", "MEMBERS"],
        "{lines:#?}"
    );
    assert_eq!(
        cells(&lines[3]),
        [
            "lab",
            "bob",
            "bob, alice",
            "active",
            "2-3",
            "16-19",
            "64G",
            "2026-12-12 09:00+00:00"
        ],
        "{lines:#?}"
    );
    assert_eq!(
        lines[lines.len() - 1],
        "Mode: self (no limits)",
        "{lines:#?}"
    );
    assert_eq!(api.requests(), ["GET /reservations "]);
}

/// Without a name, the reservation is the one the daemon's idea of the caller belongs to.
#[test]
fn reservation_show_without_a_name_shows_ones_own() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["reservation", "show"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let out = stdout(&output);
    assert_eq!(value(&out, "Name"), "lab", "{out}");
    assert_eq!(value(&out, "Members"), "bob, alice", "{out}");
    assert_eq!(api.requests(), ["GET /auth/whoami ", "GET /reservations "]);
}

#[test]
fn reservation_show_of_a_named_one_and_of_a_missing_one() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["reservation", "show", "solo"]);
    assert_eq!(value(&stdout(&output), "Name"), "solo");
    let output = sandbox.run(&api.url, &["reservation", "show", "missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "error: Reservation 'missing' not found.\n");
    assert_eq!(
        api.requests(),
        ["GET /reservations/solo ", "GET /reservations/missing "]
    );
}

#[test]
fn a_user_in_no_reservation_is_told_so() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path("token"), "carol-token\n").unwrap();
    let api = Api::start();
    for args in [
        &["reservation", "show"][..],
        &["reservation", "update", "--cpus", "4"],
        &["reservation", "leave", "--yes"],
        &["reservation", "release", "--yes"],
    ] {
        let output = sandbox.run(&api.url, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            stderr(&output),
            "error: You are not a member of any reservation.\n",
            "{args:?}"
        );
    }
    assert!(
        api.requests()
            .iter()
            .all(|r| r.starts_with("GET /auth/whoami ") || r.starts_with("GET /reservations ")),
        "{:?}",
        api.requests()
    );
}

#[test]
fn a_daemon_that_cannot_tell_who_asks_is_refused_without_a_name() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.path("token"), "old-daemon-token\n").unwrap();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["reservation", "leave", "--yes"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: The daemon cannot tell who you are: it is older than this qjob. Restart it.\n"
    );
    assert_eq!(api.requests(), ["GET /auth/whoami "]);
}

#[test]
fn reservation_create_sends_the_request_and_shows_the_result() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(
        &api.url,
        &[
            "reservation",
            "create",
            "--gpu-ids",
            "2,3",
            "--mem",
            "64G",
            "--for",
            "1d12h",
            "--name",
            "lab",
            "--member",
            "bob",
            "--member",
            "carol",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).starts_with("Created reservation lab\n╭"),
        "{}",
        stdout(&output)
    );
    assert_eq!(value(&stdout(&output), "Name"), "lab");
    let requests = api.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("POST /reservations "),
        "{requests:?}"
    );
    assert_eq!(
        body_of(&requests[0]),
        json!({
            "name": "lab", "members": ["bob", "carol"], "gpu_ids": [2, 3], "mem_mb": 65536,
            "for_sec": 129_600, "forever": false,
        })
    );
}

/// `--until` without an offset is local time and goes out in UTC.
#[test]
fn reservation_until_is_read_in_the_local_time_zone() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox
        .command(
            &sandbox.path("no-such-env-file"),
            &api.url,
            true,
            &[
                "reservation",
                "create",
                "--gpus",
                "2",
                "--until",
                "2026-12-12T18:00",
            ],
        )
        .env("TZ", "Asia/Tokyo")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        body_of(&api.requests()[0]),
        json!({"gpus": 2, "until": "2026-12-12T09:00:00Z", "members": [], "forever": false})
    );
}

#[test]
fn reservation_create_shows_the_bare_detail_of_a_conflict() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(
        &api.url,
        &[
            "reservation",
            "create",
            "--gpus",
            "2",
            "--forever",
            "--name",
            "taken",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        "error: GPU 2 is held by reservation 'lab' (bob) until 2026-12-12 09:00.\n"
    );
}

#[test]
fn reservation_update_patches_the_named_one() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(
        &api.url,
        &[
            "reservation",
            "update",
            "lab",
            "--add-member",
            "dave",
            "--remove-member",
            "bob",
            "--forever",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).starts_with("Updated reservation lab\n╭"),
        "{}",
        stdout(&output)
    );
    assert_eq!(value(&stdout(&output), "Name"), "lab");
    let requests = api.requests();
    assert!(
        requests[0].starts_with("PATCH /reservations/lab "),
        "{requests:?}"
    );
    assert_eq!(
        body_of(&requests[0]),
        json!({"forever": true, "add_members": ["dave"], "remove_members": ["bob"]})
    );
}

#[test]
fn reservation_update_without_a_name_changes_ones_own() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["reservation", "update", "--cpus", "4"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        api.requests(),
        [
            "GET /auth/whoami ",
            "GET /reservations ",
            r#"PATCH /reservations/lab {"cpus":4,"forever":false,"add_members":[],"remove_members":[]}"#,
        ]
    );
}

/// Leaving removes the caller, as the daemon names them, and nobody else.
#[test]
fn reservation_leave_removes_only_oneself() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["reservation", "leave", "--yes"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Left reservation lab\n");
    assert_eq!(
        api.requests(),
        [
            "GET /auth/whoami ",
            "GET /reservations ",
            r#"PATCH /reservations/lab {"forever":false,"add_members":[],"remove_members":["alice"]}"#,
        ]
    );
}

#[test]
fn reservation_release_deletes_and_reports_a_missing_one() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(&api.url, &["reservation", "release", "solo", "--yes"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Released reservation solo\n");
    let output = sandbox.run(&api.url, &["reservation", "release", "missing", "-y"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr(&output), "error: Reservation 'missing' not found.\n");
    assert_eq!(
        api.requests(),
        [
            "DELETE /reservations/solo ",
            "DELETE /reservations/missing "
        ]
    );
}

/// `qjob reservation <args>` with `answer` on stdin.
fn answering(sandbox: &Sandbox, api: &Api, args: &[&str], answer: &str) -> Output {
    use std::io::Write as _;
    let mut child = sandbox
        .command(&sandbox.path("no-such-env-file"), &api.url, true, args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(answer.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn leave_and_release_ask_first() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    for (args, question) in [
        (
            &["reservation", "leave"][..],
            "Leave reservation 'lab'? [y/N] ",
        ),
        (
            &["reservation", "release", "solo"],
            "Release reservation 'solo'? [y/N] ",
        ),
    ] {
        let output = answering(&sandbox, &api, args, "n\n");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stdout(&output), question, "{args:?}");
        assert_eq!(
            stderr(&output),
            "error: Aborted. Nothing was changed.\n",
            "{args:?}"
        );
    }
    assert!(
        api.requests()
            .iter()
            .all(|r| !r.starts_with("PATCH") && !r.starts_with("DELETE")),
        "{:?}",
        api.requests()
    );

    let output = answering(&sandbox, &api, &["reservation", "release", "solo"], "y\n");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "Release reservation 'solo'? [y/N] Released reservation solo\n"
    );
    assert_eq!(api.requests().last().unwrap(), "DELETE /reservations/solo ");
}

#[test]
fn set_resources_sends_the_reservation_settings() {
    let sandbox = Sandbox::new();
    let api = Api::start();
    let output = sandbox.run(
        &api.url,
        &[
            "admin",
            "set-resources",
            "--reservation-mode",
            "self",
            "--reservation-max-gpus",
            "none",
            "--reservation-max-time",
            "3d",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).starts_with("Resources updated.\n"),
        "{}",
        stdout(&output)
    );
    // The settings as the daemon answers them, which this one does not know.
    assert_eq!(value(&stdout(&output), "Reservations"), "admin only");
    assert_eq!(
        api.requests(),
        [
            r#"PUT /resources {"reservation_mode":"self","reservation_max_gpus":0,"reservation_max_sec":259200}"#
        ]
    );

    let output = sandbox.run(
        &api.url,
        &[
            "admin",
            "set-resources",
            "--reservation-max-gpus",
            "2",
            "--reservation-max-time",
            "none",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        api.requests()[1],
        r#"PUT /resources {"reservation_max_gpus":2,"reservation_max_sec":0}"#
    );

    let output = sandbox.run(
        &api.url,
        &["admin", "set-resources", "--reservation-mode", "anyone"],
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(api.requests().len(), 2);
}
