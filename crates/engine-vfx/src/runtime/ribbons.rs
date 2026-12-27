//! Ribbon trail sampling, attached weapon trails, Catmull-Rom tessellation, and jagged lightning arcs.

use super::compile::{catmull_rom, hash_signed, lerp4};
use super::types::{
    LiveLightningArc, RibbonSample, RibbonTrail, VfxAttachedRibbon, VfxLightningEvent,
    VfxRibbonStyle,
};
use super::VfxWorld;
use crate::gpu_types::{GPU_VFX_MAX_RIBBON_QUADS, GpuVfxRibbonQuad, VfxFramePacket};
use engine_core::EntityId;
use glam::{DVec3, Quat};
use std::collections::VecDeque;

impl VfxWorld {
    /// Push one dual-edge blade / energy ribbon sample `(base, tip)` for the given trail ID.
    /// Call once per frame while a slash/trail window is active; samples fade out automatically
    /// with Catmull-Rom curvature subdivision!
    #[allow(clippy::too_many_arguments)]
    pub fn push_ribbon_sample(
        &mut self,
        trail_id: u64,
        base: DVec3,
        tip: DVec3,
        color_hdr: [f32; 4],
        max_age_s: f32,
        style: VfxRibbonStyle,
        noise_erosion: f32,
        core_boost: f32,
    ) {
        self.push_ribbon_sample_full(
            trail_id,
            base,
            tip,
            color_hdr,
            max_age_s,
            style,
            noise_erosion,
            2.5,
            0.12,
            core_boost,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_ribbon_sample_full(
        &mut self,
        trail_id: u64,
        base: DVec3,
        tip: DVec3,
        color_hdr: [f32; 4],
        max_age_s: f32,
        style: VfxRibbonStyle,
        noise_erosion: f32,
        uv_scroll: f32,
        soft_fade_m: f32,
        core_boost: f32,
    ) {
        let trail = self.ribbons.entry(trail_id).or_insert_with(|| RibbonTrail {
            samples: VecDeque::with_capacity(64),
            style,
            noise_erosion,
            uv_scroll,
            soft_fade_m,
            core_boost,
        });
        trail.style = style;
        trail.noise_erosion = noise_erosion;
        trail.uv_scroll = uv_scroll;
        trail.soft_fade_m = soft_fade_m;
        trail.core_boost = core_boost;
        // Skip stationary/micro-jitter blade samples (matches UE6 Niagara Ribbon MinSegmentLength)
        // so held weapons never pile up static bright blocks.
        if let Some(front) = trail.samples.front()
            && front.tip.distance_squared(tip) < 0.0025
            && front.base.distance_squared(base) < 0.0025
        {
            return;
        }
        trail.samples.push_front(RibbonSample {
            base,
            tip,
            age_s: 0.0,
            max_age_s: max_age_s.max(0.05),
            color_hdr,
        });
        while trail.samples.len() > 48 {
            trail.samples.pop_back();
        }
    }

    /// Clear a trail immediately (e.g. between separate non-connected swings).
    pub fn break_ribbon(&mut self, trail_id: u64) {
        self.ribbons.remove(&trail_id);
    }

    /// Register or update a weapon/socket-attached ribbon trail (sampled post-animation on GPU frame).
    pub fn set_attached_ribbon(&mut self, ribbon: VfxAttachedRibbon) {
        self.attached_ribbons.insert(ribbon.trail_id, ribbon);
    }

    /// Unregister an entity-attached ribbon trail when its owner despawns or unmounts the weapon.
    pub fn remove_attached_ribbon(&mut self, trail_id: u64) {
        self.attached_ribbons.remove(&trail_id);
        self.ribbons.remove(&trail_id);
    }

    /// Sample all active entity-attached ribbon trails using post-socket world transforms.
    /// Automatically prunes entries whose attached entity no longer exists.
    pub fn sample_attached_ribbons(
        &mut self,
        mut lookup: impl FnMut(EntityId) -> Option<(DVec3, Quat)>,
    ) {
        self.attached_ribbon_scratch.clear();
        self.attached_ribbon_scratch
            .extend(self.attached_ribbons.values().copied());
        let mut idx = 0;
        while idx < self.attached_ribbon_scratch.len() {
            let r = self.attached_ribbon_scratch[idx];
            idx += 1;
            match lookup(r.entity) {
                Some((wpos, wrot)) if r.active => {
                    let base = wpos + (wrot * r.local_base).as_dvec3();
                    let tip = wpos + (wrot * r.local_tip).as_dvec3();
                    self.push_ribbon_sample(
                        r.trail_id,
                        base,
                        tip,
                        r.color_hdr,
                        r.max_age_s,
                        r.style,
                        r.noise_erosion,
                        r.core_boost,
                    );
                }
                Some(_) => {}
                None => {
                    self.attached_ribbons.remove(&r.trail_id);
                }
            }
        }
    }

    /// Spawn a crackling multi-segment jagged lightning arc between `start` and `end`.
    pub fn spawn_lightning_arc(&mut self, ev: VfxLightningEvent) {
        let segs = ev.segments.clamp(4, 32) as usize;
        let delta = ev.end - ev.start;
        let len = delta.length().max(0.05);
        let dir = delta / len;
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

    /// Age & Catmull-Rom tessellate all active Ribbon trails and jagged lightning arcs into GPU quads.
    pub(super) fn emit_ribbons_and_lightning(
        &mut self,
        dt: f32,
        camera_world_pos: DVec3,
        packet: &mut VfxFramePacket,
    ) {
        let mut dead_trails = Vec::new();
        for (&id, trail) in &mut self.ribbons {
            for s in &mut trail.samples {
                s.age_s += dt;
            }
            while trail.samples.back().is_some_and(|s| s.age_s >= s.max_age_s) {
                trail.samples.pop_back();
            }
            if trail.samples.len() < 2 {
                if trail.samples.is_empty() {
                    dead_trails.push(id);
                }
                continue;
            }
            // Tessellate each pair with 4 Catmull-Rom subdivisions for razor-smooth curved blade arcs!
            let n = trail.samples.len();
            const SUBDIV: usize = 4;
            for seg in 0..(n - 1) {
                let s0 = trail.samples[seg.saturating_sub(1)];
                let s1 = trail.samples[seg];
                let s2 = trail.samples[seg + 1];
                let s3 = trail.samples[(seg + 2).min(n - 1)];

                for sub in 0..SUBDIV {
                    if packet.ribbon_quads.len() >= GPU_VFX_MAX_RIBBON_QUADS as usize {
                        break;
                    }
                    let t0 = sub as f32 / SUBDIV as f32;
                    let t1 = (sub + 1) as f32 / SUBDIV as f32;
                    let base0 =
                        catmull_rom(s0.base, s1.base, s2.base, s3.base, t0) - camera_world_pos;
                    let tip0 = catmull_rom(s0.tip, s1.tip, s2.tip, s3.tip, t0) - camera_world_pos;
                    let base1 =
                        catmull_rom(s0.base, s1.base, s2.base, s3.base, t1) - camera_world_pos;
                    let tip1 = catmull_rom(s0.tip, s1.tip, s2.tip, s3.tip, t1) - camera_world_pos;

                    let age0 = s1.age_s + (s2.age_s - s1.age_s) * t0;
                    let age1 = s1.age_s + (s2.age_s - s1.age_s) * t1;
                    let u0 = (age0 / s1.max_age_s).clamp(0.0, 1.0);
                    let u1 = (age1 / s2.max_age_s).clamp(0.0, 1.0);
                    let c0 = lerp4(s1.color_hdr, s2.color_hdr, t0);
                    let c1 = lerp4(s1.color_hdr, s2.color_hdr, t1);

                    packet.ribbon_quads.push(GpuVfxRibbonQuad {
                        p0_u0: [base0.x as f32, base0.y as f32, base0.z as f32, u0],
                        p1_u1: [tip0.x as f32, tip0.y as f32, tip0.z as f32, u1],
                        p2_erosion: [
                            base1.x as f32,
                            base1.y as f32,
                            base1.z as f32,
                            trail.noise_erosion,
                        ],
                        p3_scroll: [
                            tip1.x as f32,
                            tip1.y as f32,
                            tip1.z as f32,
                            trail.uv_scroll,
                        ],
                        color0: c0,
                        color1: c1,
                        params: [
                            trail.style as u32 as f32,
                            trail.soft_fade_m,
                            trail.core_boost,
                            self.clock_s,
                        ],
                    });
                }
            }
        }
        for id in dead_trails {
            self.ribbons.remove(&id);
        }

        // Age & emit camera-facing quads for crackling jagged lightning arcs.
        let mut li = 0;
        while li < self.lightning_arcs.len() {
            let arc = &mut self.lightning_arcs[li];
            arc.age_s += dt;
            if arc.age_s >= arc.lifetime_s {
                self.lightning_arcs.swap_remove(li);
                continue;
            }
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
                let side = seg_dir.cross(to_cam).normalize_or_zero()
                    * (arc.width * 0.5 * (0.4 + 0.6 * fade));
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
                        self.clock_s + (arc.seed & 255) as f32 * 0.1,
                    ],
                });
            }
            li += 1;
        }
    }
}
