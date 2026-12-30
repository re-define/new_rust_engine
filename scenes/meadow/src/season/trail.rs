//! Runner ground trail stride tracker, UAF runner choreography, and RVT footpath stamps.

use super::{MeadowClock, lerp};
use engine_render_api::{GpuRvtStamp, RvtVolumeId};
use engine_sim::authoring::MoverInputCmd;
use engine_sim::{AgentBehavior, AgentMotion, AgentUpdate};
use glam::{Vec2, Vec3};
use std::{f32::consts::PI, sync::Arc};

/// Per-frame stride events: optional grass-trample stamp `(pos, dir)` and optional snow step `(pos, dir, is_left)`.
pub(super) struct TrailEvents {
    pub(super) trample: Option<(Vec2, Vec2)>,
    pub(super) step: Option<(Vec2, Vec2, bool)>,
}

/// Stride tracker emitting GPU RVT grass-trample and winter snow-footprint stamps along the runner's path.
#[derive(Default)]
pub(super) struct GroundTrailField {
    last_trample_pos: Option<Vec2>,
    last_footprint_pos: Option<Vec2>,
    left_foot: bool,
}

impl GroundTrailField {
    pub(super) fn clear(&mut self) {
        self.last_trample_pos = None;
        self.last_footprint_pos = None;
    }

    pub(super) fn update(&mut self, runner_xz: Vec2, runner_dir: Vec2) -> TrailEvents {
        let dir = runner_dir.normalize_or(Vec2::X);
        let trample = if self
            .last_trample_pos
            .is_none_or(|prev| prev.distance_squared(runner_xz) >= 0.32 * 0.32)
        {
            self.last_trample_pos = Some(runner_xz);
            Some((runner_xz, dir))
        } else {
            None
        };
        let step = if self
            .last_footprint_pos
            .is_none_or(|prev| prev.distance_squared(runner_xz) >= 0.48 * 0.48)
        {
            self.last_footprint_pos = Some(runner_xz);
            let is_left = self.left_foot;
            self.left_foot = !self.left_foot;
            Some((runner_xz, dir, is_left))
        } else {
            None
        };
        TrailEvents { trample, step }
    }
}

pub struct MeadowRunnerBehavior {
    pub clock: Arc<MeadowClock>,
}

impl AgentBehavior for MeadowRunnerBehavior {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let t = self.clock.cycle_time(agent.time.game_end_s) as f32;
        let pos = agent.mover.state.position;

        // Curve 1 (Summer `1.8..5.5s`): sweeps across foreground meadow right -> left-front -> around bell!
        // Curve 2 (Autumn `5.5..12.8s`): circles gracefully behind the left ridge so Hero Autumn shot is clean.
        // Curve 3 (Winter `12.8..18.0s`): sprints diagonally left -> right across foreground snowfield!
        let (target_xz, speed) = if t < 1.6 {
            (Vec2::new(5.8, 3.2), 2.5)
        } else if t < 5.4 {
            let u = ((t - 1.6) / 3.8).clamp(0.0, 1.0);
            let x = lerp(5.4, -4.6, u);
            let z = 3.2 + (u * PI).sin() * 1.55 - u * 1.4;
            (Vec2::new(x, z), 3.6)
        } else if t < 12.6 {
            (Vec2::new(-8.5, -2.5), 3.2)
        } else {
            let u = ((t - 12.6) / 4.8).clamp(0.0, 1.0);
            let x = lerp(-4.5, 4.4, u);
            let z = 1.6 + (u * PI).sin() * 2.2;
            (Vec2::new(x, z), 3.4)
        };

        let cur_xz = Vec2::new(pos.x as f32, pos.z as f32);
        let delta = target_xz - cur_xz;
        let dist = delta.length();
        let (move_intent, look_dir) = if dist > 0.25 {
            let dir = delta / dist;
            (
                Vec3::new(dir.x, 0.0, dir.y) * (dist / 0.6).clamp(0.35, 1.0),
                Vec3::new(dir.x, 0.0, dir.y),
            )
        } else {
            (Vec3::ZERO, Vec3::new(0.2, 0.0, 1.0).normalize())
        };

        AgentMotion {
            input: MoverInputCmd {
                move_intent,
                look_dir,
                ..Default::default()
            },
            speeds: Some((speed, speed)),
            ..Default::default()
        }
    }
}

/// Curved worn-earth footpath decals baked with zero overdraw into Meadow's RVT Surface stack
/// during Summer & Autumn (blanketed cleanly by snow in Winter).
pub(crate) fn meadow_footpath_stamps(vol: RvtVolumeId) -> [GpuRvtStamp; 5] {
    [
        (
            -3.10_f32, 1.70_f32, 0.96_f32, 0.28_f32, 1.55_f32, 0.85_f32, 0.62_f32,
        ),
        (
            -1.15_f32, 2.08_f32, 0.96_f32, 0.27_f32, 1.65_f32, 0.92_f32, 0.66_f32,
        ),
        (
            0.75_f32, 2.76_f32, 0.91_f32, 0.42_f32, 1.75_f32, 0.98_f32, 0.68_f32,
        ),
        (
            2.55_f32, 3.70_f32, 0.85_f32, 0.53_f32, 1.80_f32, 1.00_f32, 0.64_f32,
        ),
        (
            4.15_f32, 4.78_f32, 0.80_f32, 0.60_f32, 1.75_f32, 0.96_f32, 0.54_f32,
        ),
    ]
    .map(|(cx, cz, dx, dz, hl, hw, blend)| {
        GpuRvtStamp::color_decal(engine_render_api::rvt::ColorDecalDesc {
            vol,
            center_xz: [cx, cz],
            dir_xz: [dx, dz],
            half_length_m: hl,
            half_width_m: hw,
            blend,
            softness: 0.78,
            color_rgb: super::palette::FOOTPATH,
            roughness: 0.94,
        })
    })
}
