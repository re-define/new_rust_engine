//! The fixed-step player owns no animation assets. It advances at most once
//! per admitted simulation id and gives the collision solver one proposal.
use super::*;
use engine_core::motion::{MotionCommand, MotionProgram, MotionSample, MotionStep, Playback};

#[derive(Clone, Copy, Debug, Default)]
pub struct StepReport {
    pub step_id: u64,
    pub sample: Option<MotionSample>,
    pub traversal: Option<TraversalPath>,
    pub traversal_phase: f32,
    /// Before mixing with gameplay velocity.
    pub animation: Option<RootMotionDelta>,
    /// After mixing, before collision.
    pub proposed: RootMotionDelta,
    /// After sweep, slide, support correction and facing.
    pub accepted: RootMotionDelta,
    pub support: Option<EntityId>,
}

/// Zero-heap inline storage for steady-state `<= 1` fixed-step frames (`>= 60 FPS`), reusing a
/// persistent overflow buffer (zero per-frame allocation after warmup) when frames span `>= 2`
/// fixed substeps (`< 60 FPS`).
#[derive(Clone, Default)]
pub(super) struct ReportStorage {
    first: StepReport,
    len: u8,
    overflow: Vec<StepReport>,
}

impl ReportStorage {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.len = 0;
        self.overflow.clear();
    }

    #[inline]
    pub(super) fn push(&mut self, report: StepReport) {
        match self.len {
            0 => {
                self.first = report;
                self.len = 1;
            }
            1 => {
                self.overflow.clear();
                self.overflow.push(self.first);
                self.overflow.push(report);
                self.len = 2;
            }
            _ => {
                self.overflow.push(report);
                self.len = self.len.saturating_add(1);
            }
        }
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[StepReport] {
        match self.len {
            0 => &[],
            1 => std::slice::from_ref(&self.first),
            _ => self.overflow.as_slice(),
        }
    }

    #[inline]
    pub(super) fn last(&self) -> Option<&StepReport> {
        self.as_slice().last()
    }
}
#[derive(Clone, Default)]
pub(super) struct Player {
    pub pending: Option<MotionCommand>,
    last_request: Option<Playback>,
    pub current: Option<MotionSample>,
    pub previous: Option<MotionSample>,
    pub accepted: RootMotionDelta,
}

impl ProposedMove {
    pub(super) fn mix(&mut self, mode: MixMode, next: ProposedMove) {
        match mode {
            MixMode::Additive => {
                self.linear_velocity += next.linear_velocity;
                self.delta_yaw += next.delta_yaw;
            }
            MixMode::Override => *self = next,
            MixMode::Blend(w) => {
                let w = w.clamp(0., 1.);
                self.linear_velocity = self.linear_velocity.lerp(next.linear_velocity, w);
                self.delta_yaw += (next.delta_yaw - self.delta_yaw) * w;
            }
        }
    }
    pub(super) fn delta(self, dt: f32) -> RootMotionDelta {
        RootMotionDelta {
            translation: self.linear_velocity * dt,
            yaw_delta: self.delta_yaw,
        }
    }
}

impl MoverComponent {
    pub(super) fn graph_step(
        &mut self,
        graph: Option<&dyn MotionProgram>,
        proposed: &mut ProposedMove,
        dt: f32,
    ) -> Option<(RootMotionDelta, bool)> {
        let player = &mut self.frame.player;
        player.previous = player.current;
        if player.current.is_some_and(|s| s.finished) {
            player.current = None;
        }
        if let Some(command) = player.pending.take() {
            match command {
                MotionCommand::Stop => {
                    player.current = None;
                    player.last_request = None;
                }
                MotionCommand::Play(playback) if player.last_request != Some(playback) => {
                    player.last_request = Some(playback);
                    player.current = Some(MotionSample {
                        step_id: self.frame.last_step,
                        playback,
                        frame: 0.,
                        finished: false,
                    });
                    player.previous = player.current;
                }
                MotionCommand::Play(_) => {}
            }
        }
        // Traversal owns a warped contact trajectory and is exclusive.
        let mut sample = player.current.take()?;
        let graph = graph?;
        if self.state.traversal.is_some() || sample.playback.action.graph != graph.graph_id() {
            return None;
        }
        let step = MotionStep {
            entity: self.entity,
            step_id: self.frame.last_step,
            dt,
            playback: sample.playback,
            frame: sample.frame,
            position: self.state.position,
            orientation: self.state.orientation,
            velocity: self.state.velocity,
            grounded: self.state.grounded,
            proposed: proposed.delta(dt),
            previous_accepted: player.accepted,
        };
        let result = graph.step(&step)?;
        if !result.next_frame.is_finite() || result.next_frame < sample.frame {
            return None;
        }
        let output = proposed.apply_graph(
            GraphMove {
                delta: result.delta,
                mix: result.mix,
                preserve_vertical: result.preserve_vertical,
                drive_facing: result.drive_facing,
            },
            dt,
        )?;
        sample.step_id = step.step_id;
        sample.frame = result.next_frame;
        sample.finished = result.finished;
        player.current = Some(sample);
        Some(output)
    }

    /// Substep records for this frame, with no duplicates for overlapping plans.
    pub fn steps(&self) -> &[StepReport] {
        self.frame.reports.as_slice()
    }
    pub fn motion_sample(&self) -> Option<MotionSample> {
        self.frame.player.current
    }
    /// Interpolate the same pose pair as display_pose. Never interpolate
    /// between different actions, request serials or mirrored playback.
    pub fn display_motion(&self, alpha: f32) -> Option<MotionSample> {
        let player = &self.frame.player;
        let mut current = player.current?;
        if let Some(previous) = player.previous
            && previous.playback == current.playback
        {
            current.frame =
                previous.frame + (current.frame - previous.frame) * alpha.clamp(0., 1.) as f64;
        }
        Some(current)
    }
    pub fn checkpoint(&self) -> MoverCheckpoint {
        MoverCheckpoint(self.clone())
    }
    pub fn restore(&mut self, checkpoint: &MoverCheckpoint) -> bool {
        if self.entity != checkpoint.0.entity {
            return false;
        }
        self.clone_from(&checkpoint.0);
        true
    }
}

/// Local rollback data. Includes unconsumed button edges, root requests,
/// active layers, player cursors and presentation history, never a query view.
#[derive(Clone)]
pub struct MoverCheckpoint(MoverComponent);
