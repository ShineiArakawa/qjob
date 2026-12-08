//! Start-up, serving and shutdown of the daemon (design §7.1), TLS, and the cgroup holder.
//!
//! The daemon runs in process through [`serve`]: on a listener bound to `127.0.0.1:0`, with a
//! shutdown trigger instead of signals and a notifier that records the systemd messages.

mod common;

use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use common::engine_setup::{
    JOB_PATH, LIMIT, current_user, deps, fake_dir, queued_job, wait_finished,
};
use common::fake_supervisor::{Behavior, Live, release};
use common::issue_token;
use qjob_core::job::{JobId, JobStatus};
use qjob_daemon::config::{DaemonConfig, TlsFiles};
use qjob_daemon::hold::holder_target;
use qjob_daemon::serve::{DaemonError, Prepared, prepare, serve, tls_config};
use qjob_db::{JobRow, SchedulerLock, get_job};
use reqwest::{Certificate, Client, Version, tls};
use sd_notify::NotifyState;
use sqlx::{ConnectOptions, PgPool};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A poll interval no test waits for: whatever happens sooner was not caused by the timer.
const NEVER: Duration = Duration::from_secs(3600);

// Helpers

/// The password in [`test_url`]: the one sqlx connected with, or `s3cret` for a cluster that
/// trusts every connection.
fn test_password(pool: &PgPool) -> String {
    let url = pool.connect_options().to_url_lossy();
    url.password().unwrap_or("s3cret").to_owned()
}

/// The URL of the test database, with [`test_password`].
fn test_url(pool: &PgPool) -> String {
    let o = pool.connect_options();
    format!(
        "postgresql+psycopg://{}:{}@{}:{}/{}",
        o.get_username(),
        test_password(pool),
        o.get_host(),
        o.get_port(),
        o.get_database().unwrap()
    )
}

/// Settings over the test database, with the state directory and the
/// [`Behavior::UntilReleased`] fake supervisor in `tmp`.
fn config(pool: &PgPool, tmp: &Path) -> DaemonConfig {
    let deps = deps(pool, tmp, Behavior::UntilReleased);
    DaemonConfig {
        db_url: test_url(pool),
        db_pool_size: 5,
        host: "127.0.0.1".into(),
        port: 0,
        tls: None,
        poll_interval: NEVER,
        max_workers: 64,
        state_dir: deps.state_dir,
        job_cgroup: None,
        admin_users: None,
        job_path: Some(JOB_PATH.into()),
        env_file_vars: Vec::new(),
        supervisor_cmd: deps.supervisor_cmd,
        inspector_cmd: Vec::new(),
        peer_check: true,
    }
}

/// A queued job that fits the default resources: one CPU, no GPU.
async fn small_job(pool: &PgPool, tmp: &Path) -> JobId {
    let job = queued_job(pool, tmp, |job| {
        job.req_cpus = 1;
        job.req_gpus = 0;
    })
    .await;
    job.id
}

async fn row(pool: &PgPool, id: &JobId) -> JobRow {
    get_job(pool, id).await.unwrap().unwrap()
}

/// Whether the scheduler lock is free; takes and releases it.
async fn lock_is_free(url: &str) -> bool {
    match SchedulerLock::try_acquire(url).await.unwrap() {
        Some(lock) => {
            lock.release().await.unwrap();
            true
        }
        None => false,
    }
}

/// A fake cgroup v2 directory: `cgroup.controllers` and an empty `cgroup.subtree_control`.
fn fake_cgroup(tmp: &Path) -> PathBuf {
    let root = tmp.join("cgroup");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("cgroup.controllers"), "cpuset memory\n").unwrap();
    fs::write(root.join("cgroup.subtree_control"), "").unwrap();
    root
}

fn config_error(result: Result<Prepared, DaemonError>) -> String {
    match result {
        Err(DaemonError::Config(message)) => message,
        Err(other) => panic!("expected a configuration error, got {other:?}"),
        Ok(_) => panic!("expected a configuration error, got a prepared daemon"),
    }
}

/// The messages a daemon sent to systemd, in order.
#[derive(Clone, Default)]
struct Notices {
    messages: Arc<Mutex<Vec<String>>>,
    /// A path whose presence is recorded when `READY=1` arrives.
    watched: Option<PathBuf>,
    present_at_ready: Arc<OnceLock<bool>>,
}

impl Notices {
    fn watching(path: PathBuf) -> Self {
        Self {
            watched: Some(path),
            ..Self::default()
        }
    }

    fn push(&self, state: &NotifyState<'_>) {
        if let (NotifyState::Ready, Some(path)) = (state, &self.watched) {
            let _ = self.present_at_ready.set(path.exists());
        }
        self.messages.lock().unwrap().push(state.to_string());
    }

    fn all(&self) -> Vec<String> {
        self.messages.lock().unwrap().clone()
    }

    /// Whether the watched path existed when `READY=1` arrived; `None` before that.
    fn present_at_ready(&self) -> Option<bool> {
        self.present_at_ready.get().copied()
    }

    async fn wait_for(&self, message: &str) {
        let deadline = Instant::now() + LIMIT;
        while !self.all().iter().any(|m| m == message) {
            assert!(
                Instant::now() < deadline,
                "no {message} among {:?}",
                self.all()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// A daemon run by [`serve`] in a task.
struct Daemon {
    addr: SocketAddr,
    notices: Notices,
    trigger: oneshot::Sender<()>,
    task: JoinHandle<Result<(), DaemonError>>,
}

impl Daemon {
    async fn start(config: DaemonConfig) -> Self {
        Self::start_with(config, Notices::default()).await
    }

    async fn start_with(config: DaemonConfig, notices: Notices) -> Self {
        let prepared = prepare(&config).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink = notices.clone();
        let (trigger, triggered) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let shutdown = async {
                let _ = triggered.await;
            };
            let notify = move |state: NotifyState<'_>| sink.push(&state);
            serve(&config, prepared, listener, shutdown, notify).await
        });
        Self {
            addr,
            notices,
            trigger,
            task,
        }
    }

    fn url(&self, scheme: &str, path: &str) -> String {
        format!("{scheme}://{}{path}", self.addr)
    }

    /// Triggers the shutdown; returns what `serve` returned and the messages sent after the
    /// trigger.
    async fn stop(self) -> (Result<(), DaemonError>, Vec<String>) {
        let Self {
            notices,
            trigger,
            mut task,
            ..
        } = self;
        let before = notices.all().len();
        trigger.send(()).unwrap();
        let result = join(&mut task).await;
        (result, notices.all()[before..].to_vec())
    }

    /// Waits for `serve` to return without triggering the shutdown.
    async fn finished(&mut self) -> Result<(), DaemonError> {
        join(&mut self.task).await
    }
}

async fn join(task: &mut JoinHandle<Result<(), DaemonError>>) -> Result<(), DaemonError> {
    tokio::time::timeout(LIMIT, task)
        .await
        .expect("serve did not return")
        .unwrap()
}

fn plain_client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

/// `GET /health` must answer 200 with `{"status": "ok"}`; returns the HTTP version used.
async fn health(client: &Client, url: &str) -> Version {
    let response = client.get(url).timeout(LIMIT).send().await.unwrap();
    let version = response.version();
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body, serde_json::json!({ "status": "ok" }));
    version
}

// Tokens and the user at the other end of the connection

/// `GET /auth/whoami` with `token`: the status and the body.
async fn whoami(daemon: &Daemon, token: &str) -> (u16, serde_json::Value) {
    let response = plain_client()
        .get(daemon.url("http", "/auth/whoami"))
        .bearer_auth(token)
        .timeout(LIMIT)
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

/// A token taken from another user is of no use on the host itself.
#[sqlx::test(migrations = false)]
async fn a_token_counts_only_from_a_process_of_its_user(pool: PgPool) {
    if nix::unistd::geteuid().is_root() {
        return;
    }
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let me = current_user();
    let mine = issue_token(&pool, &me).await;
    let roots = issue_token(&pool, "root").await;
    let nobodys = issue_token(&pool, "no-such-user-qjob-test").await;
    let daemon = Daemon::start(config(&pool, tmp.path())).await;

    let (status, body) = whoami(&daemon, &mine).await;
    assert_eq!(
        (status, body["username"].as_str()),
        (200, Some(me.as_str()))
    );

    let (status, body) = whoami(&daemon, &roots).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        body["detail"],
        format!(
            "This token belongs to 'root', but the request comes from a process of '{me}' on \
             this host."
        )
    );
    let (status, body) = whoami(&daemon, &nobodys).await;
    assert_eq!(status, 403, "{body}");

    // An unknown token is still just that.
    let (status, _) = whoami(&daemon, "not-a-token").await;
    assert_eq!(status, 401);
    daemon.stop().await.0.unwrap();
}

/// Behind a local proxy every request comes from the proxy's user, so the check can be off.
#[sqlx::test(migrations = false)]
async fn the_peer_check_can_be_switched_off(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let token = issue_token(&pool, "no-such-user-qjob-test").await;
    let mut config = config(&pool, tmp.path());
    config.peer_check = false;
    let daemon = Daemon::start(config).await;

    let (status, body) = whoami(&daemon, &token).await;
    assert_eq!(
        (status, body["username"].as_str()),
        (200, Some("no-such-user-qjob-test"))
    );
    daemon.stop().await.0.unwrap();
}

// prepare

#[sqlx::test(migrations = false)]
async fn outdated_schema_is_config_error(pool: PgPool) {
    let tmp = tempfile::tempdir().unwrap();
    let config = config(&pool, tmp.path());

    let message = config_error(prepare(&config).await);

    assert!(message.contains("qjob admin migrate"), "{message}");
    assert!(!message.contains(&test_password(&pool)), "{message}");
    assert!(lock_is_free(&config.db_url).await);
}

#[sqlx::test(migrations = false)]
async fn unreachable_database_fails_soon_without_the_password(pool: PgPool) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    config.db_url = format!("postgresql://qjob:s3cret@127.0.0.1:{port}/qjob");
    let started = Instant::now();

    let result = prepare(&config).await;

    assert!(started.elapsed() < Duration::from_secs(10));
    let Err(DaemonError::Other(error)) = result else {
        panic!("expected a database error");
    };
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!("127.0.0.1:{port}/qjob")),
        "{message}"
    );
    assert!(!message.contains("s3cret"), "{message}");
}

#[sqlx::test(migrations = false)]
async fn held_lock_is_reported(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let config = config(&pool, tmp.path());
    let held = SchedulerLock::try_acquire(&config.db_url)
        .await
        .unwrap()
        .unwrap();

    let result = prepare(&config).await;

    assert!(
        matches!(result, Err(DaemonError::LockHeld)),
        "{:?}",
        result.err()
    );
    held.release().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn missing_job_cgroup_is_config_error(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    let file = tmp.path().join("file");
    fs::write(&file, "").unwrap();
    let plain = tmp.path().join("plain");
    fs::create_dir(&plain).unwrap();

    for path in [tmp.path().join("absent"), file, plain] {
        config.job_cgroup = Some(path.clone());
        let message = config_error(prepare(&config).await);
        assert!(message.contains(path.to_str().unwrap()), "{message}");
        assert!(lock_is_free(&config.db_url).await, "{message}");
    }
}

#[sqlx::test(migrations = false)]
async fn unwritable_job_cgroup_is_config_error(pool: PgPool) {
    if nix::unistd::geteuid().is_root() {
        return;
    }
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    let root = fake_cgroup(tmp.path());
    let control = root.join("cgroup.subtree_control");
    fs::set_permissions(&control, fs::Permissions::from_mode(0o444)).unwrap();
    config.job_cgroup = Some(root);

    let message = config_error(prepare(&config).await);

    assert!(message.contains("cpuset controller"), "{message}");
    assert!(message.contains(control.to_str().unwrap()), "{message}");
    assert!(lock_is_free(&config.db_url).await, "{message}");
}

#[sqlx::test(migrations = false)]
async fn no_job_cgroup_means_no_controllers(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let config = config(&pool, tmp.path());

    let prepared = prepare(&config).await.unwrap();

    assert!(prepared.cgroup.is_none());
    assert!(prepared.host.controllers.is_none());
    assert!(!lock_is_free(&config.db_url).await);
    prepared.lock.release().await.unwrap();
}

#[sqlx::test(migrations = false)]
async fn job_cgroup_is_prepared(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    let root = fake_cgroup(tmp.path());
    config.job_cgroup = Some(root.clone());

    let prepared = prepare(&config).await.unwrap();

    let cgroup = prepared.cgroup.as_ref().unwrap();
    assert_eq!(cgroup.path, root);
    assert_eq!(prepared.host.controllers, Some(cgroup.controllers));
    assert!(root.join("supervisor").is_dir());
    prepared.lock.release().await.unwrap();
}

// The life cycle

/// Starts a daemon with one queued job and checks that the start-up wake starts it.
async fn start_with_a_job(pool: &PgPool, tmp: &Path) -> (Daemon, JobId, Live) {
    qjob_db::migrate(pool).await.unwrap();
    let id = small_job(pool, tmp).await;
    let config = config(pool, tmp);
    // The directory of a job the database does not know; the start-up reconciliation removes it.
    let leftover = config
        .state_dir
        .join("jobs")
        .join(JobId::generate().as_str());
    fs::create_dir_all(&leftover).unwrap();
    let daemon = Daemon::start_with(config, Notices::watching(leftover.clone())).await;

    assert_eq!(
        health(&plain_client(), &daemon.url("http", "/health")).await,
        Version::HTTP_11
    );
    let live = Live::wait(&fake_dir(tmp), id.as_str()).await;
    assert_eq!(row(pool, &id).await.status, JobStatus::Running);
    daemon.notices.wait_for("READY=1").await;
    assert_eq!(daemon.notices.all()[0], "READY=1");
    // READY=1 came after the start-up reconciliation. This cannot show that it came after the
    // server began to accept: the listener is bound before `serve` starts, so a connection made
    // earlier waits in the backlog and is answered all the same.
    assert_eq!(daemon.notices.present_at_ready(), Some(false));
    assert!(!leftover.exists());
    (daemon, id, live)
}

/// Stops the daemon and checks that the stop was clean and left the job alone.
async fn stop_leaving_the_job(pool: &PgPool, daemon: Daemon, id: &JobId, live: &Live) {
    let (result, after) = daemon.stop().await;
    result.unwrap();
    assert_eq!(after.first().map(String::as_str), Some("STOPPING=1"));
    assert!(lock_is_free(&test_url(pool)).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(live.is_alive(), "the supervisor was stopped");
    assert_eq!(row(pool, id).await.status, JobStatus::Running);
}

#[sqlx::test(migrations = false)]
async fn queued_job_starts_at_once_and_stop_leaves_it_running(pool: PgPool) {
    let tmp = tempfile::tempdir().unwrap();
    let (daemon, id, live) = start_with_a_job(&pool, tmp.path()).await;

    stop_leaving_the_job(&pool, daemon, &id, &live).await;

    live.terminate();
    live.exited().await;
}

#[sqlx::test(migrations = false)]
async fn restart_reattaches_to_a_running_job(pool: PgPool) {
    let tmp = tempfile::tempdir().unwrap();
    let (daemon, id, live) = start_with_a_job(&pool, tmp.path()).await;
    stop_leaving_the_job(&pool, daemon, &id, &live).await;

    let daemon = Daemon::start(config(&pool, tmp.path())).await;
    health(&plain_client(), &daemon.url("http", "/health")).await;
    daemon.notices.wait_for("READY=1").await;
    assert_eq!(row(&pool, &id).await.status, JobStatus::Running);
    assert!(live.is_alive());

    release(&fake_dir(tmp.path()), id.as_str());
    let job = wait_finished(&pool, &id).await;
    assert_eq!(job.status, JobStatus::Done);
    assert_eq!(job.exit_code, Some(0));
    let (result, after) = daemon.stop().await;
    result.unwrap();
    assert_eq!(after.first().map(String::as_str), Some("STOPPING=1"));
}

#[sqlx::test(migrations = false)]
async fn plain_http_serves_health(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(config(&pool, tmp.path())).await;

    let version = health(&plain_client(), &daemon.url("http", "/health")).await;

    assert_eq!(version, Version::HTTP_11);
    daemon.stop().await.0.unwrap();
}

#[sqlx::test(migrations = false)]
async fn vanished_job_cgroup_stops_the_daemon(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    let root = fake_cgroup(tmp.path());
    config.job_cgroup = Some(root.clone());
    config.poll_interval = Duration::from_millis(50);
    let url = config.db_url.clone();
    let mut daemon = Daemon::start(config).await;
    daemon.notices.wait_for("STATUS=0 running, 0 queued").await;
    assert_eq!(
        daemon.notices.all()[..2],
        ["READY=1", "STATUS=0 running, 0 queued"]
    );

    fs::remove_dir_all(&root).unwrap();

    let result = daemon.finished().await;
    let error = result.expect_err("the daemon kept running without its cgroup");
    assert!(matches!(error, DaemonError::Other(_)), "{error:?}");
    assert!(
        error.to_string().contains(root.to_str().unwrap()),
        "{error}"
    );
    assert!(daemon.notices.all().iter().any(|m| m == "STOPPING=1"));
    assert!(lock_is_free(&url).await);
}

#[sqlx::test(migrations = false)]
async fn job_cgroup_that_cannot_take_jobs_stops_the_daemon_at_once(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let id = small_job(&pool, tmp.path()).await;
    let mut config = config(&pool, tmp.path());
    // Prepared, but with no holder and no `cgroup.procs`: no job can be placed in it.
    let root = fake_cgroup(tmp.path());
    config.job_cgroup = Some(root.clone());
    let url = config.db_url.clone();
    let mut daemon = Daemon::start(config).await;

    // The poll interval is an hour: only the engine's end can stop the daemon this soon.
    let error = daemon
        .finished()
        .await
        .expect_err("the daemon kept running with a job cgroup that cannot take jobs");

    assert!(matches!(error, DaemonError::Other(_)), "{error:?}");
    let message = format!("{error:#}");
    assert!(message.contains(root.to_str().unwrap()), "{message}");
    assert!(daemon.notices.all().iter().any(|m| m == "STOPPING=1"));
    assert!(lock_is_free(&url).await);
    let job = row(&pool, &id).await;
    assert_eq!((job.status, job.started_at), (JobStatus::Queued, None));
}

#[sqlx::test(migrations = false)]
async fn lost_lock_stops_the_daemon(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    config.poll_interval = Duration::from_millis(50);
    let mut daemon = Daemon::start(config).await;
    daemon.notices.wait_for("READY=1").await;

    end_lock_session(&pool).await;

    let error = daemon
        .finished()
        .await
        .expect_err("the daemon kept running without its lock");
    assert!(matches!(error, DaemonError::Other(_)), "{error:?}");
    assert!(error.to_string().contains("lock"), "{error}");
    assert!(daemon.notices.all().iter().any(|m| m == "STOPPING=1"));
}

/// Ends the session that holds the scheduler lock of this test's database.
async fn end_lock_session(pool: &PgPool) {
    let ended: Vec<bool> = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE application_name = 'qjob-lock' AND datname = current_database()",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(ended, [true]);
}

#[sqlx::test(migrations = false)]
async fn stuck_status_query_does_not_hide_a_lost_lock(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    config.poll_interval = Duration::from_millis(50);
    let mut daemon = Daemon::start(config).await;
    daemon.notices.wait_for("READY=1").await;

    // Every query on the jobs table now waits, the job count of STATUS= among them.
    let mut blocker = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE qjob.jobs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let deadline = Instant::now() + LIMIT;
    loop {
        let counting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' AND query LIKE '%FILTER (WHERE status%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if counting > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "no job count waits");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    end_lock_session(&pool).await;

    // The count gives up after 5 s and the next check finds the lock gone.
    daemon.notices.wait_for("STOPPING=1").await;
    // Lets the engine's pass finish, so that the engine can stop.
    blocker.rollback().await.unwrap();
    let error = daemon
        .finished()
        .await
        .expect_err("the daemon kept running without its lock");
    assert!(error.to_string().contains("lock"), "{error}");
}

// TLS

/// A self-signed certificate for 127.0.0.1 and its key, written to `tmp` as `<name>.crt` and
/// `<name>.key`; returns the files and the certificate in PEM.
fn self_signed(tmp: &Path, name: &str) -> (TlsFiles, String) {
    let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let pem = certified.cert.pem();
    let files = TlsFiles {
        cert: tmp.join(format!("{name}.crt")),
        key: tmp.join(format!("{name}.key")),
    };
    fs::write(&files.cert, &pem).unwrap();
    fs::write(&files.key, certified.signing_key.serialize_pem()).unwrap();
    (files, pem)
}

/// Whether a rustls error is among the causes of `error`, also inside I/O errors, whose
/// `source` skips the error they wrap.
fn caused_by_tls(error: &(dyn std::error::Error + 'static)) -> bool {
    if error.is::<rustls::Error>() {
        return true;
    }
    if let Some(inner) = error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::get_ref)
        && caused_by_tls(inner)
    {
        return true;
    }
    error.source().is_some_and(caused_by_tls)
}

#[sqlx::test(migrations = false)]
async fn tls_is_1_3_with_h2(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (files, pem) = self_signed(tmp.path(), "server");
    let mut config = config(&pool, tmp.path());
    config.tls = Some(files);
    let daemon = Daemon::start(config).await;
    let url = daemon.url("https", "/health");
    let ca = Certificate::from_pem(pem.as_bytes()).unwrap();

    let client = Client::builder()
        .tls_certs_only([ca.clone()])
        .no_proxy()
        .build()
        .unwrap();
    assert_eq!(health(&client, &url).await, Version::HTTP_2);

    let old = Client::builder()
        .tls_certs_only([ca])
        .tls_version_max(tls::Version::TLS_1_2)
        .no_proxy()
        .build()
        .unwrap();
    let error = old
        .get(&url)
        .timeout(LIMIT)
        .send()
        .await
        .expect_err("a TLS 1.2 client was served");
    assert!(error.is_connect(), "{error:?}");
    assert!(caused_by_tls(&error), "{error:?}");

    daemon.stop().await.0.unwrap();
}

#[test]
fn tls_config_offers_h2_then_http_1_1() {
    let tmp = tempfile::tempdir().unwrap();
    let (files, _) = self_signed(tmp.path(), "server");

    let config = tls_config(&files).unwrap();

    assert_eq!(
        config.alpn_protocols,
        [b"h2".to_vec(), b"http/1.1".to_vec()]
    );
}

#[sqlx::test(migrations = false)]
async fn bad_tls_files_are_config_errors(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (good, _) = self_signed(tmp.path(), "good");
    let (other, _) = self_signed(tmp.path(), "other");
    let garbage = tmp.path().join("garbage.pem");
    fs::write(&garbage, "-----BEGIN hunter2\nhunter2\n").unwrap();
    let absent = tmp.path().join("absent.pem");
    let cases = [
        (absent.clone(), good.key.clone(), vec![absent]),
        (garbage.clone(), good.key.clone(), vec![garbage.clone()]),
        (good.cert.clone(), garbage.clone(), vec![garbage.clone()]),
        (
            good.cert.clone(),
            good.cert.clone(),
            vec![good.cert.clone()],
        ),
        (
            good.cert.clone(),
            other.key.clone(),
            vec![good.cert.clone(), other.key.clone()],
        ),
    ];

    for (cert, key, named) in cases {
        let mut config = config(&pool, tmp.path());
        config.tls = Some(TlsFiles { cert, key });
        let url = config.db_url.clone();
        let prepared = prepare(&config).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();

        let result = serve(&config, prepared, listener, async {}, |_| {}).await;

        let Err(DaemonError::Config(message)) = result else {
            panic!("expected a configuration error, got {result:?}");
        };
        for path in &named {
            assert!(message.contains(path.to_str().unwrap()), "{message}");
        }
        assert!(!message.contains("hunter2"), "{message}");
        assert!(lock_is_free(&url).await);
    }
}

#[sqlx::test(migrations = false)]
async fn run_checks_tls_before_anything_else(pool: PgPool) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    config.db_url = format!("postgresql://qjob:s3cret@127.0.0.1:{port}/qjob");
    let cert = tmp.path().join("absent.crt");
    config.tls = Some(TlsFiles {
        cert: cert.clone(),
        key: tmp.path().join("absent.key"),
    });
    let started = Instant::now();

    let result = qjob_daemon::run(config).await;

    // The database comes first otherwise: a connection error after 5 s.
    let Err(DaemonError::Config(message)) = result else {
        panic!("expected a configuration error, got {result:?}");
    };
    assert!(message.contains(cert.to_str().unwrap()), "{message}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

// The cgroup holder

#[test]
fn holder_target_points_into_holder() {
    let mount = Path::new("/sys/fs/cgroup");
    assert_eq!(
        holder_target("0::/system.slice/qjob-jobs.service\n", mount),
        Ok(Some(PathBuf::from(
            "/sys/fs/cgroup/system.slice/qjob-jobs.service/holder/cgroup.procs"
        )))
    );
    assert_eq!(
        holder_target("0::/system.slice/qjob-jobs.service/holder\n", mount),
        Ok(None)
    );
}

#[test]
fn holder_target_follows_the_mount_of_a_hybrid_host() {
    // As on systemd's hybrid setup: the v1 hierarchies, then the cgroup v2 one, mounted aside.
    let own = "11:memory:/system.slice/qjob-jobs.service\n\
               1:name=systemd:/system.slice/qjob-jobs.service\n\
               0::/system.slice/qjob-jobs.service\n";
    assert_eq!(
        holder_target(own, Path::new("/sys/fs/cgroup/unified")),
        Ok(Some(PathBuf::from(
            "/sys/fs/cgroup/unified/system.slice/qjob-jobs.service/holder/cgroup.procs"
        )))
    );
}

#[test]
fn holder_target_needs_a_unified_cgroup_below_the_root() {
    let mount = Path::new("/sys/fs/cgroup");
    assert_eq!(holder_target("0::/\n", mount), Ok(None));
    assert_eq!(holder_target("", mount), Ok(None));
    assert_eq!(
        holder_target("1:name=systemd:/x\n0::/user.slice/u.service\n", mount),
        Ok(Some(PathBuf::from(
            "/sys/fs/cgroup/user.slice/u.service/holder/cgroup.procs"
        )))
    );
}

#[test]
fn holder_target_never_leaves_the_mount() {
    let mount = Path::new("/sys/fs/cgroup");
    for line in [
        "0::/../../etc\n",
        "0::/system.slice/../../etc\n",
        "0::/./x\n",
    ] {
        let refused = holder_target(line, mount).expect_err(line);
        assert!(refused.contains(line[3..].trim_end()), "{refused}");
    }
}
