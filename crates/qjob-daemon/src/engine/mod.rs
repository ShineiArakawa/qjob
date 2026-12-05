//! Job engine: scheduling, supervisor start-up, reconciliation and job finalisation.
//!
//! One task owns every job's life-cycle and handles [`Event`]s one at a time. A job belongs to
//! its supervisor process, which outlives the engine: the engine starts, watches and signals
//! supervisors and records their outcome, but never stops one because it stops itself.

mod finalize;
mod launch;
mod reconcile;

use std::collections::HashMap;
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
    /// Period of the self-sent [`Event::Tick`].
    pub poll_interval: Duration,
}

/// Where a job the engine answers for stands.
enum Watch {
    /// The supervisor runs; its pidfd is shared with the thread that waits for its exit.
    Running(Arc<OwnedFd>),
    /// The supervisor has exited and its outcome still has to be recorded.
    Pending,
}

/// The job engine; see the [module documentation](self).
pub struct Engine {
    deps: EngineDeps,
    handle: EngineHandle,
    rx: mpsc::UnboundedReceiver<Event>,
    watched: HashMap<JobId, Watch>,
}

impl Engine {
    /// Creates the engine; `handle` must send to `rx`.
    #[must_use]
    pub fn new(deps: EngineDeps, handle: EngineHandle, rx: mpsc::UnboundedReceiver<Event>) -> Self {
        Self {
            deps,
            handle,
            rx,
            watched: HashMap::new(),
        }
    }

    /// Handles events one at a time until [`Event::Shutdown`]; running supervisors are left alone.
    pub async fn run(mut self) {
        while let Some(event) = self.rx.recv().await {
            match event {
                Event::SupervisorExited(id) => {
                    if !self.watched.contains_key(&id) {
                        debug!(job = %id, "exit of an unwatched supervisor ignored");
                    } else if let Err(error) = self.collect(&id).await {
                        warn!(job = %id, "cannot record the end of the job: {error:#}");
                    }
                }
                Event::Cancel(id) => self.cancel(&id),
                Event::Tick => {
                    self.retry_pending().await;
                    if let Err(error) = self.reconcile().await {
                        warn!("cannot reconcile the jobs: {error:#}");
                    }
                }
                Event::Shutdown(reply) => {
                    let _ = reply.send(());
                    return;
                }
                // Scheduling comes with Task 18.
                Event::Wake => {}
            }
        }
    }

    /// Sends SIGTERM to the supervisor of `id`; does nothing if none is running.
    pub fn cancel(&self, id: &JobId) {
        let Some(Watch::Running(pidfd)) = self.watched.get(id) else {
            debug!(job = %id, "no running supervisor to cancel");
            return;
        };
        match pidfd_send_signal(pidfd.as_fd(), nix::libc::SIGTERM) {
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
    /// The wait runs on a thread of its own: registering a raw descriptor with tokio's reactor
    /// needs `unsafe`, and a blocking-pool task would hold up the runtime's shutdown.
    fn watch(&mut self, id: &JobId, pidfd: OwnedFd, child: Option<Child>) {
        let pidfd = Arc::new(pidfd);
        self.watched
            .insert(id.clone(), Watch::Running(Arc::clone(&pidfd)));
        let handle = self.handle.clone();
        let job = id.clone();
        let spawned = thread::Builder::new()
            .name("qjob-watch".into())
            .spawn(move || wait_for_exit(job, &pidfd, child, &handle));
        if let Err(error) = spawned {
            error!(job = %id, "cannot watch the supervisor: {error}");
        }
    }
}

/// Blocks until the supervisor behind `pidfd` exits, reaps `child` and tells the engine.
fn wait_for_exit(id: JobId, pidfd: &OwnedFd, child: Option<Child>, handle: &EngineHandle) {
    loop {
        let mut fds = [PollFd::new(pidfd.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, PollTimeout::NONE) {
            Ok(_) => break,
            Err(Errno::EINTR) => {}
            Err(error) => {
                error!(job = %id, "stopped watching the supervisor: {error}");
                return;
            }
        }
    }
    if let Some(mut child) = child {
        match child.wait() {
            Ok(status) => debug!(job = %id, %status, "supervisor exited"),
            Err(error) => warn!(job = %id, "cannot reap the supervisor: {error}"),
        }
    }
    handle.send(Event::SupervisorExited(id));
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
