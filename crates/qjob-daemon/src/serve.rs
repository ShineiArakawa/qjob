//! Start-up, serving and shutdown of the daemon (design §7.1).
//!
//! [`run`] adds the process-level parts — signals, the listening socket, systemd — to
//! [`prepare`] and [`serve`], which tests drive directly. Stopping never touches supervisors
//! or jobs: they outlive the daemon, and the next start reconciles with them.

use std::fs;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow};
use axum::Router;
use axum_server::Handle;
use axum_server::accept::LocalAddrAcceptor;
use axum_server::tls_rustls::{RustlsAcceptor, RustlsConfig};
use qjob_db::{
    DbError, SchedulerLock, SchemaStatus, count_jobs, describe_target, get_resources, schema_status,
};
use qjob_supervisor::cgroup::prepare_root;
use rustls::ServerConfig;
use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sd_notify::NotifyState;
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};
use tracing::{error, info, warn};

use crate::auth::AdminPolicy;
use crate::config::{DaemonConfig, TlsFiles};
use crate::engine::{CgroupRoot, Engine, EngineDeps, EngineHandle, MIN_POLL_INTERVAL};
use crate::inspect::Inspector;
use crate::jobenv::JobEnv;
use crate::logind::remove_ipc_enabled;
use crate::peer;
use crate::routes;
use crate::state::{AppState, HostInfo};
use crate::topology;

/// Exit code for a configuration error; systemd does not restart the daemon after it.
pub const EXIT_CONFIG: u8 = 78;

/// How long requests in flight may take once the shutdown has begun.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the engine may take to finish the event in hand.
const ENGINE_STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// How long the lock connection may take to answer; a hung connection counts as a lost lock.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
/// How long releasing the lock may take; the connection is closed after it, which releases it.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest time from the shutdown to the return of [`serve`]; with the runtime's shutdown, it
/// stays well below the unit's `TimeoutStopSec=30`.
pub const STOP_TIMEOUT: Duration = DRAIN_TIMEOUT
    .saturating_add(ENGINE_STOP_TIMEOUT)
    .saturating_add(RELEASE_TIMEOUT);
/// How long connecting to the database may take at start-up.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long counting the jobs for `STATUS=` may take.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the daemon could not start or had to stop.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// A setting is wrong; ends the process with [`EXIT_CONFIG`].
    #[error("{0}")]
    Config(String),
    /// Another scheduler holds the advisory lock.
    #[error("another scheduler holds the lock")]
    LockHeld,
    /// Anything else; systemd restarts the daemon.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// What the first half of the start-up yields.
pub struct Prepared {
    /// Database connections.
    pub pool: PgPool,
    /// The scheduler's advisory lock.
    pub lock: SchedulerLock,
    /// The job cgroup; `None` without `job_cgroup`.
    pub cgroup: Option<CgroupRoot>,
    /// The host's resources.
    pub host: HostInfo,
}

/// Starts in the order of design §7.1 and stops on SIGTERM or SIGINT.
///
/// The TLS files are checked before anything else. A signal during [`prepare`] ends the
/// start-up at once; one during the rest of the start-up, such as the reconciliation in
/// [`serve`], is acted on right after `READY=1`.
///
/// # Errors
///
/// See [`DaemonError`]; the database URL never appears in an error.
pub async fn run(config: DaemonConfig) -> Result<(), DaemonError> {
    if let Some(files) = &config.tls {
        load_tls(files)?;
    }
    let mut shutdown = Box::pin(termination().context("cannot handle SIGTERM and SIGINT")?);
    let prepared = tokio::select! {
        prepared = prepare(&config) => prepared?,
        () = &mut shutdown => return Ok(()),
    };
    let address = (config.host.as_str(), config.port);
    let listener = match TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            release(prepared.lock).await;
            return Err(
                anyhow!("cannot listen on {}:{}: {error}", config.host, config.port).into(),
            );
        }
    };
    serve(&config, prepared, listener, shutdown, notify_systemd).await
}

/// The first half of the start-up: database, schema, lock, job cgroup and topology.
///
/// Logs an error when memory limits are enforced but the job cgroup has no `memory`
/// controller, a warning when it has no `cpuset` controller, and a warning when the managed
/// CPUs include some the topology does not show.
///
/// # Errors
///
/// [`DaemonError::Config`] for an invalid URL, a schema that is not current and an unusable
/// `job_cgroup`; [`DaemonError::LockHeld`]; [`DaemonError::Other`] when the database fails or
/// a connection takes over 5 seconds. The lock is released again on any error after it was
/// taken.
pub async fn prepare(config: &DaemonConfig) -> Result<Prepared, DaemonError> {
    let target =
        describe_target(&config.db_url).map_err(|error| DaemonError::Config(error.to_string()))?;
    let pool = within(
        CONNECT_TIMEOUT,
        qjob_db::connect(&config.db_url, config.db_pool_size),
    )
    .await
    .with_context(|| format!("cannot connect to the database {target}"))?;
    check_schema(&pool, &target).await?;
    let lock = within(CONNECT_TIMEOUT, SchedulerLock::try_acquire(&config.db_url))
        .await
        .with_context(|| format!("cannot take the scheduler lock on {target}"))?
        .ok_or(DaemonError::LockHeld)?;
    match inspect_host(config, &pool).await {
        Ok((cgroup, host)) => Ok(Prepared {
            pool,
            lock,
            cgroup,
            host,
        }),
        Err(error) => {
            release(lock).await;
            Err(error)
        }
    }
}

/// The second half: reconciles, starts the engine and serves on `listener` until `shutdown`.
///
/// Sends `READY=1` through `notify` once serving, then `STATUS=` every `poll_interval` after
/// checking the lock connection, the job cgroup and the server. A failed check or the engine's
/// end stops the daemon like `shutdown`. Stopping takes at most [`STOP_TIMEOUT`] and leaves
/// supervisors and jobs running.
///
/// # Errors
///
/// [`DaemonError::Config`] for unusable TLS files; [`DaemonError::Other`] when the start-up
/// reconciliation, a check or the engine fails. The lock is released in every case.
pub async fn serve(
    config: &DaemonConfig,
    prepared: Prepared,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
    notify: impl Fn(NotifyState<'_>),
) -> Result<(), DaemonError> {
    let Prepared {
        pool,
        mut lock,
        cgroup,
        host,
    } = prepared;
    let cgroup_dir = cgroup.as_ref().map(|root| root.path.clone());
    let result = match start(config, &pool, cgroup, host, listener).await {
        Ok(mut running) => {
            notify(NotifyState::Ready);
            let checks = Checks {
                lock: &mut lock,
                cgroup: cgroup_dir.as_deref(),
                running: &mut running,
            };
            let outcome = checks
                .until(shutdown, config.poll_interval, &pool, &notify)
                .await;
            notify(NotifyState::Stopping);
            running.stop().await;
            outcome
        }
        Err(error) => Err(error),
    };
    release(lock).await;
    result
}

/// A rustls configuration with TLS 1.3 only and ALPN `h2` then `http/1.1`.
///
/// Errors name the files but never quote them.
///
/// # Errors
///
/// Fails when a file cannot be read, holds no certificate or key, or the key does not go
/// with the certificate.
pub fn tls_config(files: &TlsFiles) -> anyhow::Result<ServerConfig> {
    let certs = read_certs(&files.cert)?;
    let key = PrivateKeyDer::from_pem_file(&files.key)
        .map_err(|error| pem_error("TLS key", &files.key, &error))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("TLS 1.3 is not available")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .with_context(|| {
            format!(
                "cannot use the TLS certificate {} with the key {}",
                files.cert.display(),
                files.key.display()
            )
        })?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
}

fn read_certs(path: &Path) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| pem_error("TLS certificate", path, &error))?;
    anyhow::ensure!(
        !certs.is_empty(),
        "the TLS certificate {} holds no certificate",
        path.display()
    );
    Ok(certs)
}

/// Describes a PEM error without the file's content, which some variants quote.
fn pem_error(what: &str, path: &Path, error: &pem::Error) -> anyhow::Error {
    let path = path.display();
    match error {
        pem::Error::Io(error) => anyhow!("cannot read the {what} {path}: {error}"),
        pem::Error::NoItemsFound => anyhow!("the {what} {path} holds no {what}"),
        _ => anyhow!("the {what} {path} is not valid PEM"),
    }
}

/// [`tls_config`], failing as [`DaemonError::Config`].
fn load_tls(files: &TlsFiles) -> Result<ServerConfig, DaemonError> {
    tls_config(files).map_err(|error| DaemonError::Config(format!("{error:#}")))
}

/// `connecting`'s result, or an error once `limit` has passed.
async fn within<T>(
    limit: Duration,
    connecting: impl Future<Output = Result<T, DbError>>,
) -> anyhow::Result<T> {
    match timeout(limit, connecting).await {
        Ok(connected) => Ok(connected?),
        Err(_) => Err(anyhow!("no connection within {limit:?}")),
    }
}

async fn check_schema(pool: &PgPool, target: &str) -> Result<(), DaemonError> {
    let status = schema_status(pool)
        .await
        .with_context(|| format!("cannot read the schema version of {target}"))?;
    match status {
        SchemaStatus::Current => Ok(()),
        SchemaStatus::Pending(pending) => Err(DaemonError::Config(format!(
            "the database schema of {target} is not up to date (pending: {}); run `qjob admin \
             migrate`",
            pending.join(", ")
        ))),
        SchemaStatus::Unknown => Err(DaemonError::Config(format!(
            "the database schema of {target} is newer than this qjob ({}); upgrade qjob, as \
             `qjob admin migrate` does not downgrade",
            env!("CARGO_PKG_VERSION")
        ))),
    }
}

/// Prepares the job cgroup and detects the topology; checks them against the settings.
async fn inspect_host(
    config: &DaemonConfig,
    pool: &PgPool,
) -> Result<(Option<CgroupRoot>, HostInfo), DaemonError> {
    let path = config.job_cgroup.clone();
    let (cgroup, topology) = tokio::task::spawn_blocking(move || {
        let cgroup = path.map(open_cgroup).transpose()?;
        Ok::<_, DaemonError>((cgroup, topology::detect(Path::new("/"))))
    })
    .await
    .context("inspecting the host")??;
    let resources = get_resources(pool)
        .await
        .context("cannot read the resource settings")?;
    if let Some(root) = cgroup.as_ref().filter(|root| !root.controllers.memory)
        && resources.enforce_mem
    {
        error!(
            "memory limits are enforced, but the memory controller is not available in {}; \
             jobs run without memory limits",
            root.path.display()
        );
    }
    topology::warn_unknown_cpus(&topology, resources.total_cpus);
    let host = HostInfo {
        topology,
        controllers: cgroup.as_ref().map(|root| root.controllers),
    };
    Ok((cgroup, host))
}

/// Checks that `path` is a cgroup v2 directory and enables the controllers. Blocking.
fn open_cgroup(path: PathBuf) -> Result<CgroupRoot, DaemonError> {
    let shown = path.display();
    let problem = match fs::metadata(&path) {
        Ok(meta) if !meta.is_dir() => Some("is not a directory".to_owned()),
        Ok(_) if !path.join("cgroup.controllers").is_file() => {
            Some("is not a cgroup v2 directory".to_owned())
        }
        Ok(_) => None,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some("does not exist".to_owned()),
        Err(error) => Some(format!("cannot be read: {error}")),
    };
    if let Some(problem) = problem {
        return Err(DaemonError::Config(format!(
            "the job cgroup {shown} {problem}"
        )));
    }
    let controllers = prepare_root(&path).map_err(|error| {
        DaemonError::Config(format!("cannot prepare the job cgroup {shown}: {error}"))
    })?;
    if !controllers.cpuset {
        warn!(
            "the cpuset controller is not available in {shown}: CPU sets cannot be enforced by \
             the cgroup; jobs are only pinned by CPU affinity"
        );
    }
    info!(
        cpuset = controllers.cpuset,
        memory = controllers.memory,
        "using the job cgroup {shown}"
    );
    Ok(CgroupRoot { path, controllers })
}

/// The engine and the server, once both run.
struct Running {
    engine: EngineHandle,
    /// `None` once the engine's end has been seen.
    engine_task: Option<JoinHandle<anyhow::Result<()>>>,
    server: Handle<SocketAddr>,
    server_task: JoinHandle<io::Result<()>>,
}

/// Reconciles, starts the engine and starts serving; stops what it started when it fails.
async fn start(
    config: &DaemonConfig,
    pool: &PgPool,
    cgroup: Option<CgroupRoot>,
    host: HostInfo,
    listener: TcpListener,
) -> Result<Running, DaemonError> {
    let tls = match &config.tls {
        Some(files) => Some(RustlsConfig::from_config(Arc::new(load_tls(files)?))),
        None => None,
    };
    if config.peer_check {
        // Found out now: later, every request with a token would fail instead.
        peer::probe().map_err(|error| {
            DaemonError::Config(format!(
                "The kernel does not tell who owns a socket ({error}), which QJOB_PEER_CHECK \
                 needs. Set QJOB_PEER_CHECK=off to accept a token from any user of this host."
            ))
        })?;
    } else {
        warn!("QJOB_PEER_CHECK is off: a token is accepted from any user of this host");
    }
    if remove_ipc_enabled().await == Some(true) {
        warn!(
            "systemd-logind has RemoveIPC=yes: it deletes a user's /dev/shm files and System V \
             IPC when their last session ends, which breaks jobs still using them; set \
             RemoveIPC=no in logind.conf"
        );
    }

    let drop_privileges = nix::unistd::geteuid().is_root();
    let deps = EngineDeps {
        pool: pool.clone(),
        state_dir: config.state_dir.clone(),
        cgroup,
        supervisor_cmd: config.supervisor_cmd.clone(),
        host_topology: host.topology.clone(),
        env: JobEnv::new(config.job_path.clone(), drop_privileges)
            .with_env_file(config.env_file_vars.clone()),
        drop_privileges,
        max_workers: config.max_workers,
        poll_interval: config.poll_interval,
    };
    let (engine, events) = EngineHandle::channel();
    let mut core = Engine::new(deps, engine.clone(), events);
    core.reconcile()
        .await
        .context("cannot reconcile the jobs at start-up")?;
    let engine_task = tokio::spawn(core.run());
    // The engine's first periodic pass is a whole interval away.
    engine.wake();

    let app = routes::router(AppState {
        pool: pool.clone(),
        engine: engine.clone(),
        admin: Arc::new(AdminPolicy::new(config.admin_users.as_deref())),
        host: Arc::new(host),
        // Only a daemon that runs jobs as their users sees more than they do.
        inspector: if drop_privileges {
            Inspector::Helper {
                command: config.inspector_cmd.clone(),
                drop_privileges,
            }
        } else {
            Inspector::InProcess
        },
        peer_check: config.peer_check,
    });
    let server = Handle::new();
    let server_task = spawn_server(listener, tls, app, server.clone());
    let running = Running {
        engine,
        engine_task: Some(engine_task),
        server,
        server_task,
    };
    let Some(address) = running.server.listening().await else {
        running.stop().await;
        return Err(anyhow!("the HTTP server did not start").into());
    };
    let scheme = if config.tls.is_some() {
        "https"
    } else {
        "http"
    };
    info!("listening on {scheme}://{address}");
    Ok(running)
}

fn spawn_server(
    listener: TcpListener,
    tls: Option<RustlsConfig>,
    app: Router,
    handle: Handle<SocketAddr>,
) -> JoinHandle<io::Result<()>> {
    let server = axum_server::Server::<SocketAddr>::from_listener(listener).handle(handle);
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    // Both ends of each connection reach the handlers, which ask the kernel who the client is.
    let addresses = LocalAddrAcceptor::new();
    match tls {
        Some(tls) => {
            let acceptor = RustlsAcceptor::new(tls).acceptor(addresses);
            tokio::spawn(server.acceptor(acceptor).serve(service))
        }
        None => tokio::spawn(server.acceptor(addresses).serve(service)),
    }
}

impl Running {
    /// Waits until the engine ends by itself and returns why; never completes once that is seen.
    async fn engine_end(&mut self) -> anyhow::Error {
        let Some(task) = self.engine_task.as_mut() else {
            return std::future::pending().await;
        };
        let ended = task.await;
        self.engine_task = None;
        match ended {
            Ok(Ok(())) => anyhow!("the engine has stopped"),
            Ok(Err(error)) => error.context("the engine has stopped"),
            Err(error) => anyhow!("the engine has failed: {error}"),
        }
    }

    /// Stops serving, then the engine; supervisors and jobs are left alone.
    async fn stop(self) {
        self.server.graceful_shutdown(Some(DRAIN_TIMEOUT));
        match self.server_task.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => warn!("the HTTP server failed: {error}"),
            Err(error) => warn!("the HTTP server task failed: {error}"),
        }
        let Some(mut engine_task) = self.engine_task else {
            return;
        };
        let engine = self.engine;
        let stopped = timeout(ENGINE_STOP_TIMEOUT, async {
            engine.shutdown().await;
            (&mut engine_task).await
        })
        .await;
        match stopped {
            Ok(Ok(Ok(()))) => info!("the engine has stopped"),
            Ok(Ok(Err(error))) => error!("the engine has stopped: {error:#}"),
            Ok(Err(error)) => error!("the engine has failed: {error}"),
            Err(_) => {
                error!(
                    "the engine did not stop within {ENGINE_STOP_TIMEOUT:?}; leaving it: jobs it \
                     had marked running but not yet launched will be recorded as lost by the \
                     next start"
                );
                engine_task.abort();
            }
        }
    }
}

/// What the daemon checks while it runs.
struct Checks<'a> {
    lock: &'a mut SchedulerLock,
    cgroup: Option<&'a Path>,
    running: &'a mut Running,
}

impl Checks<'_> {
    /// Reports the job counts, then checks and reports them again every `period`, until
    /// `shutdown` completes, a check fails or the engine ends. Everything is raced against
    /// `shutdown`; between checks, also against the engine's end.
    async fn until(
        mut self,
        shutdown: impl Future<Output = ()>,
        period: Duration,
        pool: &PgPool,
        notify: &impl Fn(NotifyState<'_>),
    ) -> Result<(), DaemonError> {
        let period = period.max(MIN_POLL_INTERVAL);
        let mut ticks = interval_at(Instant::now() + period, period);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut shutdown = std::pin::pin!(shutdown);
        tokio::select! {
            () = &mut shutdown => return Ok(()),
            () = report_status(pool, notify) => {}
        }
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                error = self.running.engine_end() => {
                    error!("stopping: {error:#}");
                    return Err(error.into());
                }
                _ = ticks.tick() => {}
            }
            let pass = async {
                self.check().await?;
                report_status(pool, notify).await;
                anyhow::Ok(())
            };
            tokio::select! {
                () = &mut shutdown => return Ok(()),
                passed = pass => {
                    if let Err(error) = passed {
                        error!("stopping: {error:#}");
                        return Err(error.into());
                    }
                }
            }
        }
    }

    async fn check(&mut self) -> anyhow::Result<()> {
        match timeout(LOCK_TIMEOUT, self.lock.is_alive()).await {
            Ok(true) => {}
            Ok(false) => anyhow::bail!("lost the scheduler lock: its connection has failed"),
            Err(_) => anyhow::bail!(
                "lost the scheduler lock: its connection did not answer within {LOCK_TIMEOUT:?}"
            ),
        }
        if let Some(path) = self.cgroup {
            let exists = tokio::fs::metadata(path)
                .await
                .is_ok_and(|meta| meta.is_dir());
            anyhow::ensure!(exists, "the job cgroup {} is gone", path.display());
        }
        anyhow::ensure!(
            !self.running.server_task.is_finished(),
            "the HTTP server has stopped"
        );
        Ok(())
    }
}

/// Sends `STATUS=` with the numbers of running and queued jobs.
///
/// A count that fails or takes over 5 seconds is only logged, so that it cannot hold up the
/// checks.
async fn report_status(pool: &PgPool, notify: &impl Fn(NotifyState<'_>)) {
    match timeout(STATUS_TIMEOUT, count_jobs(pool)).await {
        Ok(Ok(counts)) => notify(NotifyState::Status(&format!(
            "{} running, {} queued",
            counts.active, counts.queued
        ))),
        Ok(Err(error)) => warn!("cannot count the jobs: {error}"),
        Err(_) => warn!("counting the jobs took over {STATUS_TIMEOUT:?}"),
    }
}

/// Unlocks; a connection that fails or hangs is closed instead, which frees the lock too.
async fn release(lock: SchedulerLock) {
    match timeout(RELEASE_TIMEOUT, lock.release()).await {
        Ok(Ok(())) => info!("released the scheduler lock"),
        Ok(Err(error)) => warn!("closed the scheduler lock's connection: {error}"),
        Err(_) => warn!("closed the scheduler lock's connection after it did not answer"),
    }
}

/// Completes on the first SIGTERM or SIGINT.
fn termination() -> io::Result<impl Future<Output = ()>> {
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        let name = tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
        };
        info!("{name} received; stopping");
    })
}

fn notify_systemd(state: NotifyState<'_>) {
    if let Err(error) = sd_notify::notify(&[state]) {
        warn!("cannot notify systemd: {error}");
    }
}
