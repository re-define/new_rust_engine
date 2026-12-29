#[cfg(test)]
mod tests;

use crate::backend::{PhysicsBackend, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsStamp};
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_core::time::{FIXED_DT, FrameTime};
use std::thread::{self, JoinHandle};

struct Step {
    inputs: PhysicsInputBuffer,
    time: FrameTime,
    recycled_out: Option<PhysicsOutputBuffer>,
}

/// Dedicated asynchronous Physics Thread using the runtime’s sealed step plan,
/// with one submission in flight and recyclable input/output buffers.
pub struct PhysicsThread {
    tx: Option<Sender<Step>>,
    rx: Receiver<(PhysicsOutputBuffer, PhysicsInputBuffer)>,
    recycled_out: Option<PhysicsOutputBuffer>,
    recycled_in: Option<PhysicsInputBuffer>,
    in_flight: bool,
    join: Option<JoinHandle<()>>,
}

impl PhysicsThread {
    pub fn spawn<B: PhysicsBackend>(backend: B) -> Result<Self> {
        Self::with_trace(backend, Default::default())
    }
    pub fn with_trace<B: PhysicsBackend>(
        mut backend: B,
        trace: engine_core::trace::Trace,
    ) -> Result<Self> {
        let (tx, cmd_rx) = bounded::<Step>(1);
        let (out_tx, rx) = bounded::<(PhysicsOutputBuffer, PhysicsInputBuffer)>(1);

        let join = thread::Builder::new()
            .name("engine-physics-thread".into())
            .spawn(move || {
                while let Ok(Step {
                    mut inputs,
                    time,
                    recycled_out,
                }) = cmd_rx.recv()
                {
                    let source = trace.frame(time.frame_id).step(time.steps.last_step);
                    let _simulation = source.span("Physics", "Advance");
                    source.mark(
                        "Physics",
                        "StepPlan",
                        &[("steps", u64::from(time.steps.count))],
                    );
                    backend.advance(&inputs, FIXED_DT, time.steps.count);
                    let mut out = recycled_out.unwrap_or_default();
                    backend.write_outputs(&mut out);
                    out.stamp = PhysicsStamp {
                        submission_frame: time.frame_id,
                        steps: time.steps,
                    };
                    inputs.clear();
                    if out_tx.send((out, inputs)).is_err() {
                        break;
                    }
                }
            })?;

        Ok(Self {
            tx: Some(tx),
            rx,
            recycled_out: None,
            recycled_in: None,
            in_flight: false,
            join: Some(join),
        })
    }

    /// Take a recycled `PhysicsInputBuffer` (cleared, retaining `Vec` capacities) for the next frame.
    pub fn take_recycled_input(&mut self) -> PhysicsInputBuffer {
        self.recycled_in.take().unwrap_or_default()
    }

    /// Return a previously consumed `PhysicsOutputBuffer` so its `Vec` allocations are recycled cleanly.
    pub fn recycle_output(&mut self, mut buf: PhysicsOutputBuffer) {
        buf.clear();
        self.recycled_out = Some(buf);
    }

    pub fn submit_step(&mut self, inputs: PhysicsInputBuffer, time: FrameTime) -> Result<()> {
        anyhow::ensure!(
            !self.in_flight,
            "collect the previous physics step before submitting another"
        );
        let recycled_out = self.recycled_out.take();
        self.tx
            .as_ref()
            .expect("active physics thread")
            .send(Step {
                inputs,
                time,
                recycled_out,
            })?;
        self.in_flight = true;
        Ok(())
    }

    pub fn collect_previous_output(&mut self) -> Result<Option<PhysicsOutputBuffer>> {
        if !self.in_flight {
            return Ok(None);
        }
        self.in_flight = false;
        let (out, recycled_in) = self.rx.recv()?;
        self.recycled_in = Some(recycled_in);
        Ok(Some(out))
    }
}

impl Drop for PhysicsThread {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
