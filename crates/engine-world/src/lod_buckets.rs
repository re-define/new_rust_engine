//! UE 5.10 `MassLOD`-inspired 250-bucket count-capped LOD calculator + ±10% staggered
//! variable tick-rate controller (`TMassLODCalculator` + `TMassLODTickRateController`).
//!
//! Guarantees hard per-tier entity budgets in linear O(N) time without sorting:
//! 1. **Pass 1**: compute closest viewer distance + frustum visibility, accumulate into
//!    `MAX_BUCKETS_PER_LOD` (250) equal-width distance buckets per tier, separating
//!    visible entities from off-frustum entities.
//! 2. **Count Clamping**: walk buckets inward-to-outward (visible first, then off-frustum)
//!    and clamp each tier's effective cutoff distance as soon as `lod_max_count[tier]` is hit.
//! 3. **Pass 2**: assign final `LodTier` with inward-promotion distance hysteresis, compute
//!    continuous significance `[0.0, 3.0]`, and advance each entity's ±10% jittered tick countdown.

use engine_core::EntityId;
use glam::{DVec3, Vec3};
use std::collections::HashMap;

/// Exact bucket resolution per LOD distance band (matches UE 5.10 `TMassLODCalculator::MaxBucketsPerLOD`).
pub const MAX_BUCKETS_PER_LOD: usize = 250;

/// Four-tier simulation / animation LOD levels (ordered finest -> coarsest).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LodTier {
    #[default]
    High = 0,
    Medium = 1,
    Low = 2,
    Off = 3,
}

impl LodTier {
    pub const COUNT: usize = 4;

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn from_index(i: usize) -> Self {
        match i {
            0 => Self::High,
            1 => Self::Medium,
            2 => Self::Low,
            _ => Self::Off,
        }
    }
}

/// Visibility classification relative to active viewers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LodVisibility {
    #[default]
    CanBeSeen,
    CulledByFrustum,
    CulledByDistance,
}

/// Viewer frustum approximation for LOD distance & visibility scoring.
#[derive(Clone, Copy, Debug)]
pub struct LodViewer {
    pub position: DVec3,
    pub forward: Vec3,
    /// Cosine of half-cone angle (`cos(half_fov)`). Use `-1.0` for omnidirectional viewers.
    pub fov_cos: f32,
}

impl LodViewer {
    pub fn omnidirectional(position: DVec3) -> Self {
        Self {
            position,
            forward: Vec3::Z,
            fov_cos: -1.0,
        }
    }

    pub fn from_fov(position: DVec3, forward: Vec3, half_fov_rad: f32) -> Self {
        Self {
            position,
            forward: forward.normalize_or_zero(),
            fov_cos: half_fov_rad.cos(),
        }
    }
}

/// Configuration for `LodBucketScheduler`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LodBucketConfig {
    /// Base start distance (metres) for `[High, Medium, Low, Off]` when visible in frustum.
    /// `High` spans `[d[0], d[1])`, `Medium` spans `[d[1], d[2])`, `Low` spans `[d[2], d[3])`, `Off` is `>= d[3]`.
    pub base_visible_dist: [f32; 4],
    /// Base start distance (metres) for `[High, Medium, Low, Off]` when outside frustum.
    pub base_off_frustum_dist: [f32; 4],
    /// Maximum entities allowed in each tier (`[High, Medium, Low, Off]`).
    pub lod_max_count: [u32; 4],
    /// Percentage inward hysteresis when promoting to a finer LOD (default `10.0` = 10%).
    pub buffer_hysteresis_pct: f32,
    /// Padding in metres around frustum boundary before marking an entity off-frustum.
    pub frustum_hysteresis_m: f32,
    /// Target tick interval in seconds per tier (`0.0` = tick every frame).
    pub tick_intervals_s: [f32; 4],
    /// ± fraction of deterministic jitter applied to each tick countdown (default `0.10` = ±10%).
    pub tick_jitter_fraction: f32,
}

impl Default for LodBucketConfig {
    fn default() -> Self {
        Self {
            base_visible_dist: [0.0, 28.0, 75.0, 180.0],
            base_off_frustum_dist: [0.0, 14.0, 40.0, 110.0],
            lod_max_count: [32, 96, 256, u32::MAX],
            buffer_hysteresis_pct: 10.0,
            frustum_hysteresis_m: 2.0,
            tick_intervals_s: [0.0, 1.0 / 30.0, 1.0 / 15.0, 1.0 / 5.0],
            tick_jitter_fraction: 0.10,
        }
    }
}

/// Input sample for a single entity in a frame's LOD evaluation.
#[derive(Clone, Copy, Debug)]
pub struct LodEntityInput {
    pub entity: EntityId,
    pub position: DVec3,
    pub radius: f32,
}

/// Persistent per-entity LOD and variable tick-rate state.
#[derive(Clone, Copy, Debug)]
pub struct LodEntityState {
    pub tier: LodTier,
    pub prev_tier: LodTier,
    pub visibility: LodVisibility,
    /// Continuous significance in `[0.0, 3.0]` (`3.0` = closest High, `0.0` = Off).
    pub significance: f32,
    pub closest_dist: f32,
    /// Remaining countdown in seconds until the next scheduled tick.
    pub next_tick_countdown_s: f32,
    /// Accumulated delta time since last tick (reset after ticking).
    accumulated_dt: f32,
    /// True on frames when this entity should execute its simulation/AI update.
    pub should_tick: bool,
    /// Effective delta time to pass to the entity's update when `should_tick == true`.
    pub tick_dt: f32,
    epoch: u32,
}

impl Default for LodEntityState {
    fn default() -> Self {
        Self {
            tier: LodTier::Off,
            prev_tier: LodTier::Off,
            visibility: LodVisibility::CulledByDistance,
            significance: 0.0,
            closest_dist: f32::MAX,
            next_tick_countdown_s: 0.0,
            accumulated_dt: 0.0,
            should_tick: true,
            tick_dt: 0.0,
            epoch: 0,
        }
    }
}

/// Per-frame diagnostic summary produced by `LodBucketScheduler::update`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LodBucketStats {
    pub total_entities: u32,
    pub counts: [u32; 4],
    pub ticked_this_frame: u32,
    pub effective_visible_dist: [f32; 4],
    pub effective_off_frustum_dist: [f32; 4],
}

#[derive(Clone, Copy)]
struct ScratchSample {
    entity: EntityId,
    dist: f32,
    visibility: LodVisibility,
}

/// O(N) 250-bucket count-capped LOD calculator + staggered tick-rate scheduler.
pub struct LodBucketScheduler {
    config: LodBucketConfig,
    states: HashMap<EntityId, LodEntityState>,
    visible_buckets: [[u32; MAX_BUCKETS_PER_LOD]; 3],
    off_frustum_buckets: [[u32; MAX_BUCKETS_PER_LOD]; 3],
    scratch: Vec<ScratchSample>,
    stats: LodBucketStats,
}

impl Default for LodBucketScheduler {
    fn default() -> Self {
        Self::new(LodBucketConfig::default())
    }
}

impl LodBucketScheduler {
    pub fn new(config: LodBucketConfig) -> Self {
        Self {
            config,
            states: HashMap::new(),
            visible_buckets: [[0; MAX_BUCKETS_PER_LOD]; 3],
            off_frustum_buckets: [[0; MAX_BUCKETS_PER_LOD]; 3],
            scratch: Vec::new(),
            stats: LodBucketStats {
                effective_visible_dist: config.base_visible_dist,
                effective_off_frustum_dist: config.base_off_frustum_dist,
                ..Default::default()
            },
        }
    }

    pub fn config(&self) -> LodBucketConfig {
        self.config
    }

    pub fn set_config(&mut self, config: LodBucketConfig) {
        self.config = config;
    }

    pub fn stats(&self) -> LodBucketStats {
        self.stats
    }

    pub fn state(&self, id: EntityId) -> Option<&LodEntityState> {
        self.states.get(&id)
    }

    pub fn should_tick(&self, id: EntityId) -> bool {
        self.states.get(&id).is_none_or(|s| s.should_tick)
    }

    pub fn remove_entity(&mut self, id: EntityId) {
        self.states.remove(&id);
    }

    pub fn retain_entities(&mut self, mut keep: impl FnMut(EntityId) -> bool) {
        self.states.retain(|&id, _| keep(id));
    }

    /// Evaluate LOD tiers, enforce per-tier count caps via 250-bucket histograms,
    /// and step the ±10% staggered variable tick-rate controller for all `entities`.
    pub fn update(
        &mut self,
        viewers: &[LodViewer],
        entities: &[LodEntityInput],
        dt: f32,
    ) -> LodBucketStats {
        let dt = dt.max(0.0);
        for band in &mut self.visible_buckets {
            band.fill(0);
        }
        for band in &mut self.off_frustum_buckets {
            band.fill(0);
        }
        self.scratch.clear();
        self.scratch.reserve(entities.len());

        let base_vis = self.config.base_visible_dist;
        let base_off = self.config.base_off_frustum_dist;
        let max_vis = base_vis[3];
        let max_off = base_off[3];
        let frustum_pad = self.config.frustum_hysteresis_m;

        // Pass 1: distance, frustum visibility, and 250-bucket histogram accumulation.
        for item in entities {
            let (dist, visibility) = classify_viewer_distance(
                item.position,
                item.radius,
                viewers,
                max_vis,
                max_off,
                frustum_pad,
            );
            self.scratch.push(ScratchSample {
                entity: item.entity,
                dist,
                visibility,
            });
            match visibility {
                LodVisibility::CanBeSeen => {
                    accumulate_bucket(&mut self.visible_buckets, &base_vis, dist);
                }
                LodVisibility::CulledByFrustum => {
                    accumulate_bucket(&mut self.off_frustum_buckets, &base_off, dist);
                }
                LodVisibility::CulledByDistance => {}
            }
        }

        // Compute dynamically clamped distance cutoffs honoring `lod_max_count` (visible first).
        let (eff_vis, eff_off) = self.adjust_distances_from_counts();

        // Pass 2: assign final tiers with 10% inward hysteresis, strict count enforcement,
        // continuous significance, and ±10% staggered tick countdowns.
        let mut counts = [0u32; 4];
        let mut ticked = 0u32;
        let hyst_scale = (1.0 - self.config.buffer_hysteresis_pct.clamp(0.0, 50.0) * 0.01).max(0.1);
        let intervals = self.config.tick_intervals_s;
        let jitter_frac = self.config.tick_jitter_fraction.clamp(0.0, 0.5);

        for sample in &self.scratch {
            let is_new = !self.states.contains_key(&sample.entity);
            let entry = self.states.entry(sample.entity).or_default();
            entry.prev_tier = if is_new { LodTier::Off } else { entry.tier };
            entry.visibility = sample.visibility;
            entry.closest_dist = sample.dist;

            let cutoffs = match sample.visibility {
                LodVisibility::CanBeSeen => &eff_vis,
                LodVisibility::CulledByFrustum | LodVisibility::CulledByDistance => &eff_off,
            };

            let mut tier = if sample.visibility == LodVisibility::CulledByDistance {
                LodTier::Off
            } else {
                select_tier_with_hysteresis(sample.dist, cutoffs, entry.prev_tier, hyst_scale)
            };

            // Enforce strict per-tier cap when multiple entities sit inside the exact boundary bucket.
            while tier != LodTier::Off
                && counts[tier.index()] >= self.config.lod_max_count[tier.index()]
            {
                tier = LodTier::from_index(tier.index() + 1);
            }
            counts[tier.index()] += 1;
            entry.tier = tier;
            entry.significance = compute_significance(tier, sample.dist, cutoffs);

            // Variable tick-rate controller with ±jitter_frac deterministic staggering.
            let interval = intervals[tier.index()].max(0.0);
            if is_new && interval > 0.0 {
                // Spread brand-new entities uniformly across `[0, interval]` on their first frame
                // so a freshly streamed chunk never spikes all entities on the same tick.
                let phase = hash_unit_f32(sample.entity, 0x9e37_79b9);
                entry.next_tick_countdown_s = interval * phase;
            }

            entry.accumulated_dt += dt;
            if interval <= 0.0 {
                entry.should_tick = true;
                entry.tick_dt = entry.accumulated_dt;
                entry.accumulated_dt = 0.0;
                entry.next_tick_countdown_s = 0.0;
                ticked += 1;
            } else {
                // Clamp countdown if entity just promoted into a faster-ticking tier.
                if entry.next_tick_countdown_s > interval * (1.0 + jitter_frac) {
                    entry.next_tick_countdown_s = interval;
                }
                entry.next_tick_countdown_s -= dt;
                if entry.next_tick_countdown_s <= 0.0 {
                    entry.should_tick = true;
                    entry.tick_dt = entry.accumulated_dt;
                    entry.accumulated_dt = 0.0;
                    entry.epoch = entry.epoch.wrapping_add(1);
                    let jitter =
                        (hash_unit_f32(sample.entity, entry.epoch) * 2.0 - 1.0) * jitter_frac;
                    entry.next_tick_countdown_s = (interval * (1.0 + jitter)).max(0.001);
                    ticked += 1;
                } else {
                    entry.should_tick = false;
                    entry.tick_dt = 0.0;
                }
            }
        }

        self.stats = LodBucketStats {
            total_entities: entities.len() as u32,
            counts,
            ticked_this_frame: ticked,
            effective_visible_dist: eff_vis,
            effective_off_frustum_dist: eff_off,
        };
        self.stats
    }

    fn adjust_distances_from_counts(&self) -> ([f32; 4], [f32; 4]) {
        let mut eff_vis = self.config.base_visible_dist;
        let mut eff_off = self.config.base_off_frustum_dist;

        for tier in 0..3 {
            let cap = self.config.lod_max_count[tier];
            let vis_start = self.config.base_visible_dist[tier];
            let vis_end = self.config.base_visible_dist[tier + 1];
            let vis_span = (vis_end - vis_start).max(0.0);

            let off_start = self.config.base_off_frustum_dist[tier];
            let off_end = self.config.base_off_frustum_dist[tier + 1];
            let off_span = (off_end - off_start).max(0.0);

            let mut acc = 0u32;
            let mut vis_clamped = false;
            for (b, &cnt) in self.visible_buckets[tier].iter().enumerate() {
                if acc.saturating_add(cnt) > cap {
                    let frac = b as f32 / MAX_BUCKETS_PER_LOD as f32;
                    eff_vis[tier + 1] = vis_start + vis_span * frac;
                    // Visible entities consumed the entire tier quota: clamp off-frustum band to zero width.
                    eff_off[tier + 1] = eff_off[tier];
                    vis_clamped = true;
                    break;
                }
                acc = acc.saturating_add(cnt);
            }

            if !vis_clamped {
                for (b, &cnt) in self.off_frustum_buckets[tier].iter().enumerate() {
                    if acc.saturating_add(cnt) > cap {
                        let frac = b as f32 / MAX_BUCKETS_PER_LOD as f32;
                        eff_off[tier + 1] = off_start + off_span * frac;
                        break;
                    }
                    acc = acc.saturating_add(cnt);
                }
            }

            // Guarantee monotonically non-decreasing cutoffs across tiers.
            if eff_vis[tier + 1] < eff_vis[tier] {
                eff_vis[tier + 1] = eff_vis[tier];
            }
            if eff_off[tier + 1] < eff_off[tier] {
                eff_off[tier + 1] = eff_off[tier];
            }
        }

        (eff_vis, eff_off)
    }
}

#[inline]
fn classify_viewer_distance(
    pos: DVec3,
    radius: f32,
    viewers: &[LodViewer],
    max_vis: f32,
    max_off: f32,
    frustum_pad: f32,
) -> (f32, LodVisibility) {
    if viewers.is_empty() {
        return (0.0, LodVisibility::CanBeSeen);
    }
    let mut best_dist = f32::MAX;
    let mut can_be_seen = false;
    let close_pad = (radius.max(0.0) + frustum_pad.max(0.0)).max(0.5);

    for viewer in viewers {
        let delta = (pos - viewer.position).as_vec3();
        let dist = delta.length();
        if dist < best_dist {
            best_dist = dist;
        }
        if !can_be_seen {
            if viewer.fov_cos <= -0.999 || dist <= close_pad {
                can_be_seen = true;
            } else {
                let dir = delta / dist;
                // Expand cone angle conservatively for bounding sphere radius.
                let angular_pad = (close_pad / dist).min(1.0);
                if dir.dot(viewer.forward) + angular_pad >= viewer.fov_cos {
                    can_be_seen = true;
                }
            }
        }
    }

    let visibility = if can_be_seen {
        if best_dist >= max_vis {
            LodVisibility::CulledByDistance
        } else {
            LodVisibility::CanBeSeen
        }
    } else if best_dist >= max_off {
        LodVisibility::CulledByDistance
    } else {
        LodVisibility::CulledByFrustum
    };

    (best_dist, visibility)
}

#[inline]
fn accumulate_bucket(buckets: &mut [[u32; MAX_BUCKETS_PER_LOD]; 3], base: &[f32; 4], dist: f32) {
    for tier in 0..3 {
        let start = base[tier];
        let end = base[tier + 1];
        if dist < end {
            let span = (end - start).max(1e-4);
            let t = ((dist - start) / span).clamp(0.0, 0.999999);
            let idx = (t * MAX_BUCKETS_PER_LOD as f32) as usize;
            buckets[tier][idx.min(MAX_BUCKETS_PER_LOD - 1)] += 1;
            return;
        }
    }
}

#[inline]
fn select_tier_with_hysteresis(
    dist: f32,
    cutoffs: &[f32; 4],
    prev: LodTier,
    hyst_scale: f32,
) -> LodTier {
    for tier in 0..3 {
        let mut limit = cutoffs[tier + 1];
        // Promoting inward (finer detail than prev_tier) requires crossing the inward hysteresis buffer.
        if tier < prev.index() {
            limit *= hyst_scale;
        }
        if dist < limit {
            return LodTier::from_index(tier);
        }
    }
    LodTier::Off
}

#[inline]
fn compute_significance(tier: LodTier, dist: f32, cutoffs: &[f32; 4]) -> f32 {
    match tier {
        LodTier::Off => 0.0,
        _ => {
            let i = tier.index();
            let start = cutoffs[i];
            let end = cutoffs[i + 1];
            let span = (end - start).max(1e-4);
            let frac = ((dist - start) / span).clamp(0.0, 1.0);
            (3.0 - i as f32) - frac
        }
    }
}

#[inline]
fn hash_unit_f32(id: EntityId, salt: u32) -> f32 {
    let mut x = id.to_u64() ^ (u64::from(salt).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    // Map upper 24 bits to [0.0, 1.0).
    ((x >> 40) as f32) * (1.0 / 16_777_216.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_scheduler_enforces_strict_tier_caps_and_visible_priority() {
        let cfg = LodBucketConfig {
            base_visible_dist: [0.0, 50.0, 120.0, 250.0],
            base_off_frustum_dist: [0.0, 50.0, 120.0, 250.0],
            lod_max_count: [16, 32, 64, u32::MAX],
            buffer_hysteresis_pct: 10.0,
            ..Default::default()
        };
        let mut sched = LodBucketScheduler::new(cfg);
        let viewer = LodViewer::from_fov(DVec3::ZERO, Vec3::Z, 45_f32.to_radians());

        let mut inputs = Vec::new();
        // 40 visible entities in front (+Z) and 40 behind (-Z), all inside 50 m.
        for i in 0..40u32 {
            inputs.push(LodEntityInput {
                entity: EntityId::new(i, 1),
                position: DVec3::new(0.0, 0.0, 5.0 + i as f64),
                radius: 0.5,
            });
            inputs.push(LodEntityInput {
                entity: EntityId::new(100 + i, 1),
                position: DVec3::new(0.0, 0.0, -(5.0 + i as f64)),
                radius: 0.5,
            });
        }

        let stats = sched.update(&[viewer], &inputs, 1.0 / 60.0);
        assert_eq!(stats.total_entities, 80);
        assert!(stats.counts[LodTier::High.index()] <= 16);
        assert!(stats.counts[LodTier::Medium.index()] <= 32);
        assert!(stats.effective_visible_dist[1] < 50.0);

        // Closest visible entities get High, while behind-camera entities are pushed down.
        assert_eq!(
            sched.state(EntityId::new(0, 1)).unwrap().tier,
            LodTier::High
        );
        assert_ne!(
            sched.state(EntityId::new(100, 1)).unwrap().tier,
            LodTier::High
        );
    }

    #[test]
    fn hysteresis_prevents_boundary_oscillation_and_staggering_spreads_ticks() {
        let cfg = LodBucketConfig {
            base_visible_dist: [0.0, 40.0, 100.0, 200.0],
            lod_max_count: [100, 100, 100, u32::MAX],
            buffer_hysteresis_pct: 10.0,
            tick_intervals_s: [0.0, 0.1, 0.2, 0.5],
            tick_jitter_fraction: 0.10,
            ..Default::default()
        };
        let mut sched = LodBucketScheduler::new(cfg);
        let viewer = LodViewer::omnidirectional(DVec3::ZERO);
        let e = EntityId::new(1, 1);

        // Start in Medium at 45 m.
        sched.update(
            &[viewer],
            &[LodEntityInput {
                entity: e,
                position: DVec3::Z * 45.0,
                radius: 0.5,
            }],
            0.016,
        );
        assert_eq!(sched.state(e).unwrap().tier, LodTier::Medium);

        // Step inward to 38 m (< 40 m, but > 36 m = 40 * 0.9 hysteresis cutoff): stays Medium!
        sched.update(
            &[viewer],
            &[LodEntityInput {
                entity: e,
                position: DVec3::Z * 38.0,
                radius: 0.5,
            }],
            0.016,
        );
        assert_eq!(sched.state(e).unwrap().tier, LodTier::Medium);

        // Cross 35 m (< 36 m): promotes to High!
        sched.update(
            &[viewer],
            &[LodEntityInput {
                entity: e,
                position: DVec3::Z * 35.0,
                radius: 0.5,
            }],
            0.016,
        );
        assert_eq!(sched.state(e).unwrap().tier, LodTier::High);

        // 100 Medium entities should stagger ticks across frames rather than spiking all at once.
        let crowd: Vec<_> = (0..100u32)
            .map(|i| LodEntityInput {
                entity: EntityId::new(500 + i, 1),
                position: DVec3::new(60.0, 0.0, i as f64 * 0.1),
                radius: 0.5,
            })
            .collect();
        let mut max_frame_ticks = 0u32;
        let mut total_ticks = 0u32;
        for _ in 0..30 {
            let s = sched.update(&[viewer], &crowd, 1.0 / 60.0);
            max_frame_ticks = max_frame_ticks.max(s.ticked_this_frame);
            total_ticks += s.ticked_this_frame;
        }
        assert!(
            max_frame_ticks < 45,
            "staggering should prevent all 100 entities ticking on one frame (max={max_frame_ticks})"
        );
        assert!(
            total_ticks >= 350,
            "expected ~500 ticks over 0.5s at 10Hz, got {total_ticks}"
        );
    }
}
