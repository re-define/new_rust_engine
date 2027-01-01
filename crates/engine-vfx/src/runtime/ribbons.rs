//! Ribbon trail sampling, attached weapon trails, Catmull-Rom tessellation, and jagged lightning arcs.

use super::VfxWorld;
use super::types::{
    LiveLightningArc, RibbonSample, RibbonTrail, RibbonTrailParams, VfxAttachedRibbon,
    VfxLightningEvent, VfxRibbonStyle,
};
use crate::gpu_types::{GPU_VFX_MAX_RIBBON_QUADS, GpuVfxRibbonQuad, VfxFramePacket};
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec4};
use std::collections::{HashMap, VecDeque};

/// Parameters for one dual-edge ribbon trail sample passed to [`VfxWorld::push_ribbon_sample`].
#[derive(Clone, Copy, Debug)]
pub struct VfxRibbonSample {
    pub trail_id: u64,
    pub base: DVec3,
    pub tip: DVec3,
    pub color_hdr: [f32; 4],
    pub max_age_s: f32,
    pub style: VfxRibbonStyle,
    pub noise_erosion: f32,
    pub core_boost: f32,
}

impl VfxWorld {
    /// Push one dual-edge blade / energy ribbon sample `(base, tip)` for the given trail ID.
    /// Call once per frame while a slash/trail window is active; samples fade out automatically
    /// with Catmull-Rom curvature subdivision!
    pub fn push_ribbon_sample(&mut self, sample: VfxRibbonSample) {
        push_ribbon_sample_into(
            &mut self.ribbons,
            sample.trail_id,
            RibbonSample::new(sample.base, sample.tip, sample.color_hdr, sample.max_age_s),
            RibbonTrailParams::with_defaults(sample.style, sample.noise_erosion, sample.core_boost),
        );
    }

    /// Clear a trail immediately (e.g. between separate non-connected swings).
    pub fn break_ribbon(&mut self, trail_id: u64) {
        self.ribbons.remove(&trail_id);
    }

    /// Register or update a weapon/socket-attached ribbon trail (sampled post-animation on GPU frame).
    pub fn set_attached_ribbon(&mut self, ribbon: VfxAttachedRibbon) {
        self.attached_ribbons.insert(ribbon.trail_id, ribbon);
    }

    /// Sample all active entity-attached ribbon trails using post-socket world transforms.
    /// Automatically prunes entries whose attached entity no longer exists.
    pub fn sample_attached_ribbons(
        &mut self,
        mut lookup: impl FnMut(EntityId) -> Option<(DVec3, Quat)>,
    ) {
        let ribbons = &mut self.ribbons;
        self.attached_ribbons.retain(|_, r| match lookup(r.entity) {
            Some((wpos, wrot)) => {
                if r.active {
                    let base = wpos + (wrot * r.local_base).as_dvec3();
                    let tip = wpos + (wrot * r.local_tip).as_dvec3();
                    push_ribbon_sample_into(
                        ribbons,
                        r.trail_id,
                        RibbonSample::new(base, tip, r.color_hdr, r.max_age_s),
                        RibbonTrailParams::with_defaults(r.style, r.noise_erosion, r.core_boost),
                    );
                }
                true
            }
            None => false,
        });
    }

    /// Spawn a crackling multi-segment jagged lightning arc between `start` and `end`.
    pub fn spawn_lightning_arc(&mut self, ev: VfxLightningEvent) {
        let segs = ev.segments.clamp(4, 32) as usize;
        let delta = ev.end - ev.start;
        let raw_len = delta.length();
        let dir = if raw_len > 1e-6 {
            delta / raw_len
        } else {
            DVec3::Y
        };
        let up = if dir.y.abs() > 0.9 {
            DVec3::X
        } else {
            DVec3::Y
        };
        let side_a = dir.cross(up).normalize();
        let side_b = dir.cross(side_a).normalize();
        let mut pts = Vec::with_capacity(segs + 1);
        let mut s = ev.seed ^ self.next_seed();
        for i in 0..=segs {
            let t = i as f64 / segs as f64;
            let env = (t * std::f64::consts::PI).sin(); // 0 at endpoints, 1 at center
            let mut p = ev.start.lerp(ev.end, t);
            if i > 0 && i < segs {
                let rx = hash_signed(&mut s) as f64;
                let ry = hash_signed(&mut s) as f64;
                p += (side_a * rx + side_b * ry) * (ev.jitter_m as f64) * env;
            }
            pts.push(p);
        }
        self.lightning_arcs.push(LiveLightningArc {
            points: pts,
            color_hdr: ev.color_hdr,
            width: ev.width,
            age_s: 0.0,
            lifetime_s: ev.lifetime_s.max(0.03),
            seed: ev.seed,
        });
    }

    /// Age once and report whether any trail or arc has a segment to draw.
    pub(super) fn age_ribbons_and_lightning(&mut self, dt: f32) -> bool {
        let mut has_segments = false;
        self.ribbons.retain(|_, trail| {
            for s in &mut trail.samples {
                s.age_s += dt;
            }
            while trail.samples.back().is_some_and(|s| s.age_s >= s.max_age_s) {
                trail.samples.pop_back();
            }
            has_segments |= trail.samples.len() >= 2;
            !trail.samples.is_empty()
        });
        self.lightning_arcs.retain_mut(|arc| {
            arc.age_s += dt;
            arc.age_s < arc.lifetime_s
        });
        has_segments || !self.lightning_arcs.is_empty()
    }

    pub(super) fn emit_ribbons_and_lightning(
        &self,
        camera_world_pos: DVec3,
        packet: &mut VfxFramePacket,
    ) {
        for trail in self.ribbons.values() {
            if trail.samples.len() >= 2 {
                emit_ribbon_trail(trail, camera_world_pos, packet);
            }
        }
        emit_lightning_arcs(&self.lightning_arcs, camera_world_pos, packet);
    }
}

pub(super) fn push_ribbon_sample_into(
    ribbons: &mut HashMap<u64, RibbonTrail>,
    trail_id: u64,
    sample: RibbonSample,
    params: RibbonTrailParams,
) {
    let trail = ribbons.entry(trail_id).or_insert_with(|| RibbonTrail {
        samples: VecDeque::with_capacity(64),
        params,
    });
    trail.params = params;
    // Skip stationary/micro-jitter blade samples (matches UE6 Niagara Ribbon MinSegmentLength)
    // so held weapons never pile up static bright blocks.
    if let Some(front) = trail.samples.front()
        && front.tip.distance_squared(sample.tip) < 0.0025
        && front.base.distance_squared(sample.base) < 0.0025
    {
        return;
    }
    trail.samples.push_front(sample);
    while trail.samples.len() > 48 {
        trail.samples.pop_back();
    }
}

fn emit_ribbon_trail(trail: &RibbonTrail, camera_world_pos: DVec3, packet: &mut VfxFramePacket) {
    // Tessellate each pair with 4 Catmull-Rom subdivisions for razor-smooth curved blade arcs!
    const SUBDIV: usize = 4;
    let n = trail.samples.len();
    let p = trail.params;
    for seg in 0..(n - 1) {
        if packet.ribbon_quads.len() >= GPU_VFX_MAX_RIBBON_QUADS as usize {
            break;
        }
        let s0 = trail.samples[seg.saturating_sub(1)];
        let s1 = trail.samples[seg];
        let s2 = trail.samples[seg + 1];
        let s3 = trail.samples[(seg + 2).min(n - 1)];

        let mut base0 = s1.base - camera_world_pos;
        let mut tip0 = s1.tip - camera_world_pos;
        let mut age0 = s1.age_s;
        let mut c0 = s1.color_hdr;
        let col1 = Vec4::from_array(s1.color_hdr);
        let col2 = Vec4::from_array(s2.color_hdr);

        for sub in 1..=SUBDIV {
            if packet.ribbon_quads.len() >= GPU_VFX_MAX_RIBBON_QUADS as usize {
                break;
            }
            let t1 = sub as f32 / SUBDIV as f32;
            let base1 = catmull_rom(s0.base, s1.base, s2.base, s3.base, t1) - camera_world_pos;
            let tip1 = catmull_rom(s0.tip, s1.tip, s2.tip, s3.tip, t1) - camera_world_pos;
            let age1 = s1.age_s + (s2.age_s - s1.age_s) * t1;
            let c1 = col1.lerp(col2, t1).to_array();
            let u0 = (age0 / s1.max_age_s).clamp(0.0, 1.0);
            let u1 = (age1 / s2.max_age_s).clamp(0.0, 1.0);

            packet.ribbon_quads.push(GpuVfxRibbonQuad {
                p0_u0: [base0.x as f32, base0.y as f32, base0.z as f32, u0],
                p1_u1: [tip0.x as f32, tip0.y as f32, tip0.z as f32, u1],
                p2_erosion: [
                    base1.x as f32,
                    base1.y as f32,
                    base1.z as f32,
                    p.noise_erosion,
                ],
                p3_scroll: [tip1.x as f32, tip1.y as f32, tip1.z as f32, p.uv_scroll],
                color0: c0,
                color1: c1,
                params: [
                    p.style as u32 as f32,
                    p.soft_fade_m,
                    p.core_boost,
                    packet.time_s,
                ],
            });

            base0 = base1;
            tip0 = tip1;
            age0 = age1;
            c0 = c1;
        }
    }
}

fn emit_lightning_arcs(
    arcs: &[LiveLightningArc],
    camera_world_pos: DVec3,
    packet: &mut VfxFramePacket,
) {
    // The side vector depends on the camera, so translating another view's quad is insufficient.
    for arc in arcs {
        let life_t = (arc.age_s / arc.lifetime_s).clamp(0.0, 1.0);
        let fade = (1.0 - life_t) * (1.0 - life_t);
        let col = [
            arc.color_hdr[0] * fade,
            arc.color_hdr[1] * fade,
            arc.color_hdr[2] * fade,
            arc.color_hdr[3] * fade,
        ];
        let segs = arc.points.len().saturating_sub(1);
        for s in 0..segs {
            if packet.ribbon_quads.len() >= GPU_VFX_MAX_RIBBON_QUADS as usize {
                break;
            }
            let a = (arc.points[s] - camera_world_pos).as_vec3();
            let b = (arc.points[s + 1] - camera_world_pos).as_vec3();
            let seg_dir = (b - a).normalize_or_zero();
            let mid = (a + b) * 0.5;
            let to_cam = (-mid).normalize_or_zero();
            let side =
                seg_dir.cross(to_cam).normalize_or_zero() * (arc.width * 0.5 * (0.4 + 0.6 * fade));
            let u0 = s as f32 / segs as f32;
            let u1 = (s + 1) as f32 / segs as f32;
            let p0 = a - side;
            let p1 = a + side;
            let p2 = b - side;
            let p3 = b + side;
            packet.ribbon_quads.push(GpuVfxRibbonQuad {
                p0_u0: [p0.x, p0.y, p0.z, u0],
                p1_u1: [p1.x, p1.y, p1.z, u1],
                p2_erosion: [p2.x, p2.y, p2.z, 0.25],
                p3_scroll: [p3.x, p3.y, p3.z, 8.0],
                color0: col,
                color1: col,
                params: [
                    VfxRibbonStyle::LightningArc as u32 as f32,
                    0.08,
                    3.5,
                    packet.time_s + (arc.seed & 255) as f32 * 0.1,
                ],
            });
        }
    }
}

#[inline]
fn catmull_rom(p0: DVec3, p1: DVec3, p2: DVec3, p3: DVec3, t: f32) -> DVec3 {
    let t = t as f64;
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

#[inline]
fn hash_signed(state: &mut u32) -> f32 {
    *state = state.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let w = ((*state >> ((*state >> 28).wrapping_add(4))) ^ *state).wrapping_mul(277_803_737);
    let u = ((w ^ (w >> 22)) & 0xFFFF) as f32 / 65535.0;
    u * 2.0 - 1.0
}
