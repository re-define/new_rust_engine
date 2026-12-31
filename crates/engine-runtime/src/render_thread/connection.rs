//! One command owner and one worker. Only the worker owns reply senders, so
//! queued commands cannot keep a waiter blocked after the worker exits.

use super::{FrameReply, GpuProfiler, RtMsg, WorkerExit};
use anyhow::{Context, Result, anyhow};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::thread::{self, JoinHandle};

pub(super) struct WorkerChannels {
    pub(super) ready: Sender<GpuProfiler>,
    pub(super) commands: Receiver<RtMsg>,
    pub(super) frames: Sender<FrameReply>,
    pub(super) flushed: Sender<Result<()>>,
}

struct Running {
    commands: Sender<RtMsg>,
    frames: Receiver<FrameReply>,
    flushed: Receiver<Result<()>>,
    join: JoinHandle<WorkerExit>,
}

pub(super) struct Connection(Option<Running>);

impl Connection {
    pub(super) fn spawn(
        run: impl FnOnce(WorkerChannels) -> WorkerExit + Send + 'static,
    ) -> Result<(Self, GpuProfiler)> {
        let (ready, startup) = bounded(1);
        let (commands, rx) = bounded(1);
        let (reply, frames) = bounded(1);
        let (done, flushed) = bounded(1);
        let worker = WorkerChannels {
            ready,
            commands: rx,
            frames: reply,
            flushed: done,
        };
        let join = thread::Builder::new()
            .name("engine-render-thread".into())
            .spawn(move || run(worker))?;
        let mut connection = Self(Some(Running {
            commands,
            frames,
            flushed,
            join,
        }));
        let profiler = startup
            .recv()
            .map_err(|_| connection.stopped())
            .context("starting render thread")?;
        Ok((connection, profiler))
    }

    pub(super) fn is_open(&self) -> bool {
        self.0.is_some()
    }

    fn running(&self) -> Result<&Running> {
        self.0.as_ref().context("render thread already stopped")
    }

    pub(super) fn send(&mut self, message: RtMsg) -> Result<()> {
        self.running()?
            .commands
            .send(message)
            .map_err(|_| self.stopped())
    }

    pub(super) fn frame_reply(&mut self) -> FrameReply {
        self.running()?.frames.recv().map_err(|_| self.stopped())?
    }

    pub(super) fn flush(&mut self) -> Result<()> {
        self.send(RtMsg::Flush)?;
        self.running()?.flushed.recv().map_err(|_| self.stopped())?
    }

    pub(super) fn take_swapchain(&mut self) -> WorkerExit {
        self.send(RtMsg::ShutdownTakeSwapchain)?;
        self.join().context("render thread swapchain handoff")
    }

    fn stopped(&mut self) -> anyhow::Error {
        self.join()
            .err()
            .unwrap_or_else(|| anyhow!("render thread stopped before replying"))
    }

    fn join(&mut self) -> WorkerExit {
        let Running {
            commands,
            frames,
            flushed,
            join,
        } = self.0.take().context("render thread already joined")?;
        // Disconnect both directions before waiting. This also releases a worker
        // blocked on a full reply queue if its owner abandoned a request.
        drop((commands, frames, flushed));
        join.join().map_err(|payload| {
            let reason = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("unknown panic");
            anyhow!("render thread panicked: {reason}")
        })?
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if self.is_open()
            && let Err(error) = self.join()
        {
            eprintln!("[RenderThread] shutdown failed: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{RecvTimeoutError, SendTimeoutError};
    use std::time::Duration;

    const LIMIT: Duration = Duration::from_secs(5);

    #[test]
    fn startup_failure_disconnects_and_joins_before_returning_the_cause() {
        let (exited, observed) = bounded(1);
        let result = Connection::spawn(move |channels| {
            drop(channels.ready);
            assert!(matches!(
                channels.commands.recv_timeout(LIMIT),
                Err(RecvTimeoutError::Disconnected)
            ));
            exited.send(()).unwrap();
            anyhow::bail!("invalid render graph")
        });
        let Err(error) = result else {
            panic!("startup unexpectedly succeeded")
        };
        assert!(format!("{error:#}").contains("invalid render graph"));
        assert_eq!(observed.try_recv(), Ok(()));
    }

    #[test]
    fn flush_reuses_its_channel_and_handoff_joins_the_worker() -> Result<()> {
        let (mut connection, _) = Connection::spawn(|channels| {
            channels.ready.send(GpuProfiler::default()).unwrap();
            for result in [Err(anyhow!("drain incomplete")), Ok(()), Ok(())] {
                assert!(matches!(
                    channels.commands.recv_timeout(LIMIT),
                    Ok(RtMsg::Flush)
                ));
                channels.flushed.send(result).unwrap();
            }
            assert!(matches!(
                channels.commands.recv_timeout(LIMIT),
                Ok(RtMsg::ShutdownTakeSwapchain)
            ));
            Ok(None)
        })?;
        assert_eq!(
            connection.flush().unwrap_err().to_string(),
            "drain incomplete"
        );
        connection.flush()?;
        connection.flush()?;
        assert!(connection.take_swapchain()?.is_none());
        assert!(!connection.is_open());
        assert!(connection.flush().is_err());
        Ok(())
    }

    #[test]
    fn worker_failure_surfaces_on_flush_or_handoff_and_cannot_be_retried() -> Result<()> {
        for handoff in [false, true] {
            let (mut connection, _) = Connection::spawn(|channels| {
                channels.ready.send(GpuProfiler::default()).unwrap();
                match channels.commands.recv_timeout(LIMIT).unwrap() {
                    RtMsg::Flush => panic!("lost render worker"),
                    RtMsg::ShutdownTakeSwapchain => anyhow::bail!("surface recovery failed"),
                    RtMsg::RenderFrame(_) => unreachable!(),
                }
            })?;
            let failure = if handoff {
                connection.take_swapchain().map(|_| ())
            } else {
                connection.flush()
            };
            let reason = if handoff {
                "surface recovery failed"
            } else {
                "lost render worker"
            };
            assert!(format!("{:#}", failure.unwrap_err()).contains(reason));
            assert!(!connection.is_open());
            assert!(connection.flush().is_err());
        }
        Ok(())
    }

    #[test]
    fn abandoned_full_reply_queue_cannot_hold_shutdown_open() -> Result<()> {
        let (full, wait) = bounded(1);
        let (exited, observed) = bounded(1);
        let (connection, _) = Connection::spawn(move |channels| {
            channels.ready.send(GpuProfiler::default()).unwrap();
            channels.flushed.send(Ok(())).unwrap();
            full.send(()).unwrap();
            let second = channels.flushed.send_timeout(Ok(()), LIMIT);
            assert!(matches!(second, Err(SendTimeoutError::Disconnected(_))));
            exited.send(()).unwrap();
            Ok(None)
        })?;
        wait.recv_timeout(LIMIT)?;
        drop(connection);
        assert_eq!(observed.try_recv(), Ok(()));
        Ok(())
    }
}
