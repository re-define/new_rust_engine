//! Scene-owned worker. It opens the device and decoders on load, receives
//! bounded command batches, and drops the mixer before another scene opens.
mod mixer;
mod voice;

use super::{AudioBank, AudioEvent, plan::MAX_PENDING};
use anyhow::{Context, Result, ensure};
use kira::{AudioManager, DefaultBackend};
use mixer::Mixer;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Debug, Default)]
pub struct AudioStatus {
    pub game_paused: bool,
    pub playing_or_paused: usize,
    pub starts: u64,
    pub errors: u64,
    pub last_error: Option<String>,
}

impl AudioStatus {
    fn report(&mut self, error: anyhow::Error) {
        eprintln!("[Audio] {error:#}");
        self.errors += 1;
        self.last_error = Some(format!("{error:#}"));
    }
}

struct Batch {
    paused: bool,
    events: Vec<AudioEvent>,
}

pub struct AudioOutput {
    tx: Option<SyncSender<Batch>>,
    worker: Option<JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    status: Arc<Mutex<AudioStatus>>,
    paused: bool,
}

impl AudioOutput {
    /// Wait for initial device setup and static preloads. No file I/O or
    /// device work occurs on the simulation thread during regular frames.
    pub fn open(bank: AudioBank) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(8);
        let (ready, opened) = mpsc::sync_channel(1);
        let stopping = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(AudioStatus::default()));
        let stop = stopping.clone();
        let shared = status.clone();
        let worker = thread::Builder::new()
            .name("scene-audio".into())
            .spawn(move || {
                let manager = match AudioManager::<DefaultBackend>::new(Default::default()) {
                    Ok(manager) => manager,
                    Err(error) => {
                        if ready
                            .send(Err(format!("open default audio device: {error}")))
                            .is_err()
                        {
                            eprintln!("[Audio] host left during device setup");
                        }
                        return;
                    }
                };
                let mut stats = AudioStatus::default();
                let mixer = Mixer::new(manager, &bank, |e| stats.report(e));
                *shared.lock().expect("status mutex") = stats.clone();
                if ready.send(Ok(())).is_ok() {
                    run(mixer, rx, &stop, &shared, stats);
                }
            })
            .context("spawn scene audio worker")?;
        let output = Self {
            tx: Some(tx),
            worker: Some(worker),
            stopping,
            status,
            paused: false,
        };
        opened
            .recv()
            .context("audio worker left during initialization")?
            .map_err(anyhow::Error::msg)?;
        Ok(output)
    }

    /// Submit a complete frame without blocking. An overloaded or closed
    /// transport is an error so the host can tear down any orphaned loops.
    pub fn submit(&mut self, paused: bool, events: Vec<AudioEvent>) -> Result<()> {
        if self.paused == paused && events.is_empty() {
            return Ok(());
        }
        ensure!(
            events.len() <= MAX_PENDING,
            "audio frame exceeds {MAX_PENDING} events"
        );
        self.tx
            .as_ref()
            .context("audio worker closed")?
            .try_send(Batch { paused, events })
            .context("submit audio frame")?;
        self.paused = paused;
        Ok(())
    }

    pub fn status(&self) -> AudioStatus {
        self.status.lock().expect("status mutex").clone()
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        drop(self.tx.take());
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("[Audio] scene audio worker panicked");
        }
    }
}

fn run(
    mut mixer: Mixer<DefaultBackend>,
    rx: Receiver<Batch>,
    stop: &AtomicBool,
    shared: &Mutex<AudioStatus>,
    mut stats: AudioStatus,
) {
    while !stop.load(Ordering::Acquire) {
        let batch = match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(batch) => Some(batch),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        let errors_before_poll = stats.errors;
        #[cfg(not(target_arch = "wasm32"))]
        while let Some(error) = mixer.manager.backend_mut().pop_error() {
            stats.report(anyhow::anyhow!("device error: {error}"));
        }
        mixer.prune(|e| stats.report(e));
        if let Some(batch) = batch {
            mixer.begin_batch(batch.paused);
            stats.game_paused = batch.paused;
            for event in batch.events {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let play = matches!(event, AudioEvent::Play { .. });
                match mixer.apply(event) {
                    Ok(()) => stats.starts += u64::from(play),
                    Err(error) => stats.report(error),
                }
            }
        } else if stats.errors == errors_before_poll && stats.playing_or_paused == mixer.active() {
            // Timeout still polls device errors and voice retirement. Skip
            // locking and copying the last error if neither changed.
            continue;
        }
        stats.playing_or_paused = mixer.active();
        shared.lock().expect("status mutex").clone_from(&stats);
    }
}

#[cfg(test)]
mod tests;
