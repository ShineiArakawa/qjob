//! Start-up, serving and shutdown of the daemon (design §7.1), TLS, and the cgroup holder.
//!
//! The daemon runs in process through [`serve`]: on a listener bound to `127.0.0.1:0`, with a
//! shutdown trigger instead of signals and a notifier that records the systemd messages.

mod common;

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::engine_setup::{JOB_PATH, LIMIT, deps, fake_dir, queued_job, wait_finished};
use common::fake_supervisor::{Behavior, Live, release};
use qjob_core::job::{JobId, JobStatus};
use qjob_daemon::config::{DaemonConfig, TlsFiles};
use qjob_daemon::hold::holder_target;
use qjob_daemon::serve::{DaemonError, Prepared, prepare, serve, tls_config};
use qjob_db::{JobRow, SchedulerLock, get_job};
use reqwest::{Certificate, Client, Version, tls};
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A poll interval no test waits for: whatever happens sooner was not caused by the timer.
const NEVER: Duration = Duration::from_secs(3600);

// Helpers

/// The URL of the test database, with a password the server does not check.
fn test_url(pool: &PgPool) -> String {
    let o = pool.connect_options();
    format!(
        "postgresql+psycopg://{}:s3cret@{}:{}/{}",
        o.get_username(),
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
        supervisor_cmd: deps.supervisor_cmd,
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
struct Notices(Arc<Mutex<Vec<String>>>);

impl Notices {
    fn push(&self, message: String) {
        self.0.lock().unwrap().push(message);
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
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
        let prepared = prepare(&config).await.unwrap();
        Self::start_prepared(config, prepared).await
    }

    async fn start_prepared(config: DaemonConfig, prepared: Prepared) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let notices = Notices::default();
        let sink = notices.clone();
        let (trigger, triggered) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let shutdown = async {
                let _ = triggered.await;
            };
            let notify = move |state: sd_notify::NotifyState<'_>| sink.push(state.to_string());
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

// prepare

#[sqlx::test(migrations = false)]
async fn outdated_schema_is_config_error(pool: PgPool) {
    let tmp = tempfile::tempdir().unwrap();
    let config = config(&pool, tmp.path());

    let message = config_error(prepare(&config).await);

    assert!(message.contains("qjob admin migrate"), "{message}");
    assert!(!message.contains("s3cret"), "{message}");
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
    let daemon = Daemon::start(config(pool, tmp)).await;

    assert_eq!(
        health(&plain_client(), &daemon.url("http", "/health")).await,
        Version::HTTP_11
    );
    let live = Live::wait(&fake_dir(tmp), id.as_str()).await;
    assert_eq!(row(pool, &id).await.status, JobStatus::Running);
    daemon.notices.wait_for("READY=1").await;
    assert_eq!(daemon.notices.all()[0], "READY=1");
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
    daemon.notices.wait_for("READY=1").await;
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
async fn lost_lock_stops_the_daemon(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(&pool, tmp.path());
    config.poll_interval = Duration::from_millis(50);
    let mut daemon = Daemon::start(config).await;
    daemon.notices.wait_for("READY=1").await;

    let ended: Vec<bool> = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE application_name = 'qjob-lock' AND datname = current_database()",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(ended, [true]);

    let error = daemon
        .finished()
        .await
        .expect_err("the daemon kept running without its lock");
    assert!(matches!(error, DaemonError::Other(_)), "{error:?}");
    assert!(error.to_string().contains("lock"), "{error}");
    assert!(daemon.notices.all().iter().any(|m| m == "STOPPING=1"));
}

// TLS

/// A self-signed certificate for 127.0.0.1 and its key, written to `tmp`; returns the files and
/// the certificate in PEM.
fn self_signed(tmp: &Path) -> (TlsFiles, String) {
    let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let pem = certified.cert.pem();
    let files = TlsFiles {
        cert: tmp.join("cert.pem"),
        key: tmp.join("key.pem"),
    };
    fs::write(&files.cert, &pem).unwrap();
    fs::write(&files.key, certified.signing_key.serialize_pem()).unwrap();
    (files, pem)
}

#[sqlx::test(migrations = false)]
async fn tls_is_1_3_with_h2(pool: PgPool) {
    qjob_db::migrate(&pool).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (files, pem) = self_signed(tmp.path());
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
    let refused = old.get(&url).timeout(LIMIT).send().await;
    assert!(refused.is_err(), "{refused:?}");

    daemon.stop().await.0.unwrap();
}

#[test]
fn tls_config_offers_h2_then_http_1_1() {
    let tmp = tempfile::tempdir().unwrap();
    let (files, _) = self_signed(tmp.path());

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
    let (good, _) = self_signed(tmp.path());
    let garbage = tmp.path().join("garbage.pem");
    fs::write(&garbage, "-----BEGIN hunter2\nhunter2\n").unwrap();
    let absent = tmp.path().join("absent.pem");
    let cases = [
        (absent.clone(), good.key.clone(), absent),
        (garbage.clone(), good.key.clone(), garbage.clone()),
        (good.cert.clone(), garbage.clone(), garbage.clone()),
        (good.cert.clone(), good.cert.clone(), good.cert.clone()),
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
        assert!(message.contains(named.to_str().unwrap()), "{message}");
        assert!(!message.contains("hunter2"), "{message}");
        assert!(lock_is_free(&url).await);
    }
}

// The cgroup holder

#[test]
fn holder_target_points_into_holder() {
    let mount = Path::new("/sys/fs/cgroup");
    assert_eq!(
        holder_target("0::/system.slice/qjob-jobs.service\n", mount),
        Some(PathBuf::from(
            "/sys/fs/cgroup/system.slice/qjob-jobs.service/holder/cgroup.procs"
        ))
    );
    assert_eq!(
        holder_target("0::/system.slice/qjob-jobs.service/holder\n", mount),
        None
    );
}

#[test]
fn holder_target_needs_a_unified_cgroup_below_the_root() {
    let mount = Path::new("/sys/fs/cgroup");
    assert_eq!(holder_target("0::/\n", mount), None);
    assert_eq!(holder_target("", mount), None);
    assert_eq!(
        holder_target("1:name=systemd:/x\n0::/user.slice/u.service\n", mount),
        Some(PathBuf::from(
            "/sys/fs/cgroup/user.slice/u.service/holder/cgroup.procs"
        ))
    );
}
