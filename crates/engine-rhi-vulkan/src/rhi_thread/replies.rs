//! A queued command owns its reply sender. A bounded queue can keep it alive
//! after the RHI consumer exits, while the waiting caller still owns the queue.
use anyhow::{Result, bail};
use crossbeam_channel::{Receiver, Sender, bounded, select_biased};
use std::sync::{Arc, OnceLock};

pub(super) struct Replies {
    stopped: Receiver<()>,
    failure: Arc<OnceLock<String>>,
}

/// The submission worker is the sole owner of the disconnect signal.
pub(super) struct Worker {
    alive: Option<Sender<()>>,
    failure: Arc<OnceLock<String>>,
}

pub(super) fn channel() -> (Replies, Worker) {
    let (alive, stopped) = bounded(0);
    let failure = Arc::new(OnceLock::new());
    (
        Replies {
            stopped,
            failure: failure.clone(),
        },
        Worker {
            alive: Some(alive),
            failure,
        },
    )
}

impl Worker {
    pub(super) fn fail(&mut self, reason: String) {
        self.fail_with_reply(reason, || {});
    }

    pub(super) fn fail_with_reply(&mut self, reason: String, reply: impl FnOnce()) {
        // A synchronous caller can retry the instant it receives its error.
        // Reject that retry before publishing the original, typed reply.
        self.failure.get_or_init(|| reason);
        reply();
        // Wake every caller before potentially slow device cleanup.
        drop(self.alive.take());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.fail("submission thread panicked".into());
        }
    }
}

impl Replies {
    pub(super) fn check_failure(&self) -> Result<()> {
        if let Some(reason) = self.failure.get() {
            bail!("RHI failed: {reason}");
        }
        Ok(())
    }

    pub(super) fn wait<T>(&self, reply: Receiver<T>, operation: &str) -> Result<T> {
        select_biased! {
            recv(reply) -> response => if let Ok(value) = response {
                return Ok(value);
            },
            // A normal swapchain handoff sends its answer immediately before
            // exiting. Recheck if disconnect won during select registration.
            recv(self.stopped) -> _ => if let Ok(value) = reply.try_recv() {
                return Ok(value);
            },
        }
        self.check_failure()?;
        bail!("RHI thread stopped before replying to {operation}")
    }
}
