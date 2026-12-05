//! Job engine: scheduling, supervisor start-up and job finalisation.

use qjob_core::job::JobId;
use tokio::sync::{mpsc, oneshot};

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
