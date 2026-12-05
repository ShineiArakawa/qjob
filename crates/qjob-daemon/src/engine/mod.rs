//! Job engine: scheduling, supervisor start-up, reconciliation and job finalisation.
//!
//! One task owns every job's life-cycle and handles [`Event`]s one at a time. A job belongs to
//! its supervisor process, which outlives the engine: the engine starts, watches and signals
//! supervisors and records their outcome, but never stops one because it stops itself.

mod finalize;
mod launch;
mod reconcile;
mod tick;

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use qjob_core::job::JobId;
use qjob_core::topology::Topology;
use qjob_spawn::pidfd_send_signal;
use qjob_supervisor::cgroup::Controllers;
use sqlx::PgPool;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};
use tracing::{debug, error, info, warn};

pub use finalize::{Outcome, decide};
pub use reconcile::{attach, stop_leftovers};

use crate::jobenv::JobEnv;

/// Something the engine reacts to.
#[derive(Debug)]
pub enum Event {
    /// Jobs or resources changed; run a scheduling pass.
    Wake,
    /// Cancel a running job.
    Cancel(JobId),
    /// The supervisor of a job has exited.
    SupervisorExited(JobId),
    /// The periodic pass is due.
    Tick,
    /// Stop, then answer on the sender.
    Shutdown(oneshot::Sender<()>),
}

/// Sending side of the engine's event queue.
///
/// Sends never block, and are dropped silently once the engine has stopped.
#[derive(Clone, Debug)]
pub struct EngineHandle {
    tx: mpsc::UnboundedSender<Event>,
}

impl EngineHandle {
    /// A handle and the receiver the engine reads from.
    #[must_use]
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }

    /// Sends [`Event::Wake`].
    pub fn wake(&self) {
        self.send(Event::Wake);
    }

    /// Sends [`Event::Cancel`].
    pub fn cancel(&self, id: JobId) {
        self.send(Event::Cancel(id));
    }

    /// Queues an event; does nothing once the engine has stopped.
    pub fn send(&self, event: Event) {
        if let Err(mpsc::error::SendError(event)) = self.tx.send(event) {
            tracing::debug!(?event, "engine has stopped; event dropped");
        }
    }

    /// Asks the engine to stop and waits for its answer.
    ///
    /// Returns at once if the engine has stopped, and as soon as it drops the reply sender.
    pub async fn shutdown(&self) {
        let (reply, done) = oneshot::channel();
        self.send(Event::Shutdown(reply));
        // An error only means the engine is gone, which is what was asked for.
        let _ = done.await;
    }
}

/// Why a scheduling pass or a launch failed.
#[derive(Debug, thiserror::Error)]
pub enum PassError {
    /// Something a later pass may not meet again, such as a lost database connection.
    #[error(transparent)]
    Transient(#[from] anyhow::Error),
    /// The host cannot start supervisors; the engine stops, and the daemon with it.
    #[error(transparent)]
    Fatal(anyhow::Error),
}

/// The delegated cgroup that holds the supervisors and the jobs.
#[derive(Clone, Debug)]
pub struct CgroupRoot {
    /// Its directory.
    pub path: PathBuf,
    /// Controllers enabled for the job groups.
    pub controllers: Controllers,
}

/// What the engine works with.
pub struct EngineDeps {
    /// Database connections.
    pub pool: PgPool,
    /// State directory; job directories go under `jobs/`.
    pub state_dir: PathBuf,
    /// The job cgroup; cgroups are not used when `None`.
    pub cgroup: Option<CgroupRoot>,
    /// Command that starts a supervisor; the job directory is appended as the last argument.
    pub supervisor_cmd: Vec<OsString>,
    /// NUMA nodes, CPUs and GPUs of the host.
    pub host_topology: Topology,
    /// Builds the jobs' environments.
    pub env: JobEnv,
    /// Whether jobs run as their user (the daemon runs as root).
    pub drop_privileges: bool,
    /// Most jobs running at once.
    pub max_workers: usize,
    /// Period of the engine's own [`Event::Tick`]; raised to [`MIN_POLL_INTERVAL`] if shorter.
    pub poll_interval: Duration,
}

/// Shortest period of the engine's [`Event::Tick`]; a zero period would stop the timer.
pub const MIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Pause before a failed wait for a supervisor is reported, so that a lasting failure cannot spin.
const FAILED_WAIT_PAUSE: Duration = Duration::from_secs(1);

/// A supervisor that a thread waits for.
struct Supervisor {
    /// Shared with the waiting thread.
    pidfd: Arc<OwnedFd>,
    /// Set when the supervisor is this process's child, so that it gets reaped.
    child: Option<Child>,
}

/// Where a job the engine answers for stands.
enum Watch {
    /// The supervisor runs and a thread waits for its exit.
    Running(Supervisor),
    /// The supervisor has exited and its outcome still has to be recorded.
    Pending,
}

/// The job engine; see the [module documentation](self).
pub struct Engine {
    deps: EngineDeps,
    handle: EngineHandle,
    rx: mpsc::UnboundedReceiver<Event>,
    watched: HashMap<JobId, Watch>,
    /// Supervisors started here that no thread waits for, by job.
    strays: HashMap<JobId, Child>,
    unsatisfiable: tick::Unsatisfiable,
}

impl Engine {
    /// Creates the engine; `handle` must send to `rx`.
    #[must_use]
    pub fn new(
        mut deps: EngineDeps,
        handle: EngineHandle,
        rx: mpsc::UnboundedReceiver<Event>,
    ) -> Self {
        deps.poll_interval = deps.poll_interval.max(MIN_POLL_INTERVAL);
        Self {
            deps,
            handle,
            rx,
            watched: HashMap::new(),
            strays: HashMap::new(),
            unsatisfiable: tick::Unsatisfiable::default(),
        }
    }

    /// Handles events one at a time until [`Event::Shutdown`]; running supervisors are left alone.
    ///
    /// Sends itself [`Event::Tick`] every `poll_interval`, the first a full interval after the
    /// start. A scheduling pass covers every [`Event::Wake`] queued before it, so those are
    /// dropped; the other events keep their order. Failures are logged and the loop goes on.
    ///
    /// # Errors
    ///
    /// Ends at once with a pass's [`PassError::Fatal`].
    pub async fn run(mut self) -> anyhow::Result<()> {
        let period = self.deps.poll_interval;
        let mut ticks = interval_at(Instant::now() + period, period);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut backlog = VecDeque::new();
        while let Some(event) = self.next_event(&mut backlog, &mut ticks).await {
            match event {
                Event::Wake => self.schedule(&mut backlog).await?,
                Event::Tick => {
                    self.retry_pending().await;
                    if let Err(error) = self.reconcile().await {
                        warn!("cannot reconcile the jobs: {error:#}");
                    }
                    self.schedule(&mut backlog).await?;
                }
                Event::Cancel(id) => self.cancel(&id),
                Event::SupervisorExited(id) => {
                    if !self.watched.contains_key(&id) {
                        debug!(job = %id, "exit of an unwatched supervisor ignored");
                    } else if let Err(error) = self.collect(&id).await {
                        warn!(job = %id, "cannot record the end of the job: {error:#}");
                    }
                }
                Event::Shutdown(reply) => {
                    let _ = reply.send(());
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The backlog's first event, else the next one queued or due on `ticks`; `None` once the
    /// queue has closed.
    async fn next_event(
        &mut self,
        backlog: &mut VecDeque<Event>,
        ticks: &mut Interval,
    ) -> Option<Event> {
        if let Some(event) = backlog.pop_front() {
            return Some(event);
        }
        tokio::select! {
            event = self.rx.recv() => event,
            _ = ticks.tick() => Some(Event::Tick),
        }
    }

    /// Runs a scheduling pass, after moving the events queued so far to `backlog` minus the
    /// wake-ups the pass covers; only a fatal failure is returned.
    async fn schedule(&mut self, backlog: &mut VecDeque<Event>) -> anyhow::Result<()> {
        while let Ok(event) = self.rx.try_recv() {
            if !matches!(event, Event::Wake) {
                backlog.push_back(event);
            }
        }
        match self.tick().await {
            Err(PassError::Transient(error)) => warn!("cannot schedule the queue: {error:#}"),
            Err(PassError::Fatal(error)) => return Err(error),
            Ok(()) => {}
        }
        Ok(())
    }

    /// Sends SIGTERM to the supervisor of `id`; does nothing if none is running.
    pub fn cancel(&self, id: &JobId) {
        let Some(Watch::Running(supervisor)) = self.watched.get(id) else {
            debug!(job = %id, "no running supervisor to cancel");
            return;
        };
        match pidfd_send_signal(supervisor.pidfd.as_fd(), nix::libc::SIGTERM) {
            Ok(()) => info!(job = %id, "sent SIGTERM to the supervisor"),
            Err(error) if error.raw_os_error() == Some(nix::libc::ESRCH) => {
                debug!(job = %id, "the supervisor has already exited");
            }
            Err(error) => warn!(job = %id, "cannot signal the supervisor: {error}"),
        }
    }

    /// Records the outcomes that could not be recorded before.
    pub async fn retry_pending(&mut self) {
        let pending: Vec<JobId> = self
            .watched
            .iter()
            .filter(|(_, watch)| matches!(watch, Watch::Pending))
            .map(|(id, _)| id.clone())
            .collect();
        for id in pending {
            if let Err(error) = self.collect(&id).await {
                warn!(job = %id, "still cannot record the end of the job: {error:#}");
            }
        }
    }

    /// Jobs with a running supervisor or an outcome still to record, sorted.
    #[must_use]
    pub fn watched(&self) -> Vec<JobId> {
        let mut ids: Vec<JobId> = self.watched.keys().cloned().collect();
        ids.sort_unstable();
        ids
    }

    /// The directory of job `id`: `<state_dir>/jobs/<id>`.
    #[must_use]
    pub fn job_dir(&self, id: &JobId) -> PathBuf {
        self.deps.state_dir.join("jobs").join(id.as_str())
    }

    /// Watches a supervisor until it exits, then queues [`Event::SupervisorExited`].
    ///
    /// `child` is given when the supervisor is this process's child, so that it gets reaped.
    fn watch(&mut self, id: &JobId, pidfd: OwnedFd, child: Option<Child>) {
        let supervisor = Supervisor {
            pidfd: Arc::new(pidfd),
            child,
        };
        self.start_watcher(id, supervisor);
    }

    /// Starts a thread that waits for the supervisor; the job is watched only if the thread runs.
    ///
    /// The wait runs on a thread of its own: registering a raw descriptor with tokio's reactor
    /// needs `unsafe`, and a blocking-pool task would hold up the runtime's shutdown. A job
    /// whose thread cannot start is left to the next [`Engine::reconcile`].
    fn start_watcher(&mut self, id: &JobId, supervisor: Supervisor) {
        let pidfd = Arc::clone(&supervisor.pidfd);
        let handle = self.handle.clone();
        let job = id.clone();
        let spawned = thread::Builder::new()
            .name("qjob-watch".into())
            .spawn(move || wait_for_exit(&job, &pidfd, &handle));
        match spawned {
            Ok(_) => {
                self.watched.insert(id.clone(), Watch::Running(supervisor));
            }
            Err(error) => {
                error!(job = %id, "cannot watch the supervisor, trying again later: {error}");
                self.watched.remove(id);
                if let Some(child) = supervisor.child {
                    self.strays.insert(id.clone(), child);
                }
            }
        }
    }
}

/// Blocks until the supervisor behind `pidfd` exits, then tells the engine.
///
/// A failed wait is reported too, after a pause, so that the engine looks at the job again.
fn wait_for_exit(id: &JobId, pidfd: &OwnedFd, handle: &EngineHandle) {
    loop {
        let mut fds = [PollFd::new(pidfd.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, PollTimeout::NONE) {
            Ok(_) => break,
            Err(Errno::EINTR) => {}
            Err(error) => {
                error!(job = %id, "cannot wait for the supervisor: {error}");
                thread::sleep(FAILED_WAIT_PAUSE);
                break;
            }
        }
    }
    handle.send(Event::SupervisorExited(id.clone()));
}

/// Whether the process behind `pidfd` has exited, without waiting.
fn has_exited(pidfd: &OwnedFd) -> nix::Result<bool> {
    let mut fds = [PollFd::new(pidfd.as_fd(), PollFlags::POLLIN)];
    Ok(poll(&mut fds, PollTimeout::ZERO)? > 0)
}

/// Reaps a supervisor that has exited, if it is this process's child.
async fn reap(id: &JobId, child: Option<Child>) {
    let Some(mut child) = child else {
        return;
    };
    match tokio::task::spawn_blocking(move || child.wait()).await {
        Ok(Ok(status)) => debug!(job = %id, %status, "supervisor exited"),
        Ok(Err(error)) => warn!(job = %id, "cannot reap the supervisor: {error}"),
        Err(error) => warn!(job = %id, "reaping the supervisor failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(5);

    fn id(s: &str) -> JobId {
        s.parse().unwrap()
    }

    #[test]
    fn events_arrive_in_order() {
        let (engine, mut rx) = EngineHandle::channel();
        engine.wake();
        engine.cancel(id("a1b2c3d4e5f6"));
        engine.send(Event::SupervisorExited(id("0123456789ab")));
        engine.send(Event::Tick);
        assert!(matches!(rx.try_recv(), Ok(Event::Wake)));
        assert!(matches!(rx.try_recv(), Ok(Event::Cancel(j)) if j.as_str() == "a1b2c3d4e5f6"));
        assert!(
            matches!(rx.try_recv(), Ok(Event::SupervisorExited(j)) if j.as_str() == "0123456789ab")
        );
        assert!(matches!(rx.try_recv(), Ok(Event::Tick)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn sending_after_the_engine_stopped_is_harmless() {
        let (engine, rx) = EngineHandle::channel();
        drop(rx);
        engine.wake();
        engine.cancel(id("a1b2c3d4e5f6"));
    }

    #[tokio::test]
    async fn shutdown_waits_for_the_answer() {
        let (engine, mut rx) = EngineHandle::channel();
        let answered = tokio::spawn(async move {
            let Some(Event::Shutdown(reply)) = rx.recv().await else {
                panic!("expected Shutdown");
            };
            reply.send(()).unwrap();
            rx
        });
        timeout(LIMIT, engine.shutdown()).await.unwrap();
        answered.await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_returns_when_the_engine_has_stopped() {
        let (engine, rx) = EngineHandle::channel();
        drop(rx);
        timeout(LIMIT, engine.shutdown()).await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_returns_when_the_reply_is_dropped() {
        let (engine, mut rx) = EngineHandle::channel();
        let engine_task = tokio::spawn(async move {
            let event = rx.recv().await;
            drop(event);
            rx
        });
        timeout(LIMIT, engine.shutdown()).await.unwrap();
        engine_task.await.unwrap();
    }
}
