//! Runtime handles, data channel events, emitter state, and ribbon/lightning structs.

use crate::asset::{EmitterSpawn, LoopBehavior, VfxSystemAsset, VfxSystemId};
use crate::gpu_types::VfxDynamicLight;
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use std::collections::VecDeque;
use std::sync::Arc;

/// Opaque generational handle to a live spawned VFX system instance in `VfxWorld`.
/// Low 32 bits = slot index; high 32 bits = non-zero generation counter (O(1) lookup).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VfxInstanceHandle(pub u64);

impl VfxInstanceHandle {
    #[inline]
    pub(super) fn from_parts(slot: u32, generation: u32) -> Self {
        Self((u64::from(generation) << 32) | u64::from(slot))
    }

    #[inline]
    pub(super) fn parts(self) -> (usize, u32) {
        ((self.0 & 0xFFFF_FFFF) as usize, (self.0 >> 32) as u32)
    }
}

/// Ribbon shader styling selector (matches `shaders/effects/niagara_render.slang`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum VfxRibbonStyle {
    #[default]
    BladeSlash = 0,
    LightningArc = 1,
    SmokeTrail = 3,
}

/// Event published into `VfxDataChannel` (mirrors UE 5.10 `UNiagaraDataChannel_GameplayBurst`).
#[derive(Clone, Copy, Debug)]
pub struct VfxBurstEvent {
    pub system: VfxSystemId,
    pub position: DVec3,
    pub rotation: Quat,
    pub scale: f32,
    pub color_tint: [f32; 3],
}

/// Instantaneous jagged lightning arc event published into `VfxDataChannel`.
#[derive(Clone, Copy, Debug)]
pub struct VfxLightningEvent {
    pub start: DVec3,
    pub end: DVec3,
    pub color_hdr: [f32; 4],
    pub width: f32,
    pub jitter_m: f32,
    pub segments: u32,
    pub lifetime_s: f32,
    pub seed: u32,
}

/// Decoupled VFX DataChannel (mirrors UE 5.10 `NiagaraDataChannel`) allowing UAF Animation
/// Notifies, Combat Systems, and Physics Impacts to trigger VFX without coupling to GPU passes.
#[derive(Default)]
pub struct VfxDataChannel {
    pub bursts: Vec<VfxBurstEvent>,
    pub lightning_arcs: Vec<VfxLightningEvent>,
}

impl VfxDataChannel {
    pub fn publish_burst(&mut self, event: VfxBurstEvent) {
        self.bursts.push(event);
    }

    pub fn publish_lightning(&mut self, event: VfxLightningEvent) {
        self.lightning_arcs.push(event);
    }
}

/// Per-emitter runtime state inside a live `VfxSystemInstance`.
#[derive(Clone, Debug)]
pub(super) enum VfxEmitterState {
    Sprite(SpriteEmitterState),
    Ribbon { trail_id: u64 },
    Light,
}

/// Runtime accumulator and persistent GPU slot ownership for a Sprite emitter.
#[derive(Clone, Debug)]
pub(super) struct SpriteEmitterState {
    pub spawn_accumulator: f32,
    pub particles_until_s: f64,
    pub next_burst: usize,
    pub prev_origin: DVec3,
    pub distance_accum: f32,
    /// Persistent GPU emitter constant table slot (`0..GPU_VFX_PERSISTENT_EMITTERS`)
    /// indexed by 64-byte GPU particles (`meta.x & 1023`).
    pub emitter_slot: u16,
}

impl SpriteEmitterState {
    pub(super) fn spawn_count(
        &mut self,
        spawn: &EmitterSpawn,
        age_s: f32,
        alive: bool,
        origin: DVec3,
        dt: f32,
    ) -> u32 {
        let mut count = self.consume_bursts(spawn, age_s);
        if alive && spawn.rate_per_sec > 0.0 {
            count = count.saturating_add(accumulate(
                &mut self.spawn_accumulator,
                spawn.rate_per_sec * dt,
            ));
        }
        if alive && spawn.per_meter > 0.0 {
            let moved = origin.distance(self.prev_origin) as f32;
            count = count.saturating_add(
                accumulate(&mut self.distance_accum, moved * spawn.per_meter).min(64),
            );
        }
        self.prev_origin = origin;
        count
    }

    pub(super) fn advance_culled(&mut self, spawn: &EmitterSpawn, age_s: f32, origin: DVec3) {
        self.consume_bursts(spawn, age_s);
        self.prev_origin = origin;
    }

    fn consume_bursts(&mut self, spawn: &EmitterSpawn, age_s: f32) -> u32 {
        let mut count = 0u32;
        while let Some(&(trigger, n)) = spawn.bursts.get(self.next_burst)
            && age_s >= trigger
        {
            self.next_burst += 1;
            count = count.saturating_add(n);
        }
        count
    }
}

fn accumulate(remainder: &mut f32, amount: f32) -> u32 {
    let total = *remainder + amount;
    let whole = total.floor();
    // A saturating float-to-u32 cast must not turn an oversized integral part into
    // future emissions. This also keeps an overflowing distance product out of history.
    *remainder = if total.is_finite() {
        total - whole
    } else {
        0.0
    };
    whole as u32
}

/// Active spawned Niagara system instance in the world.
#[derive(Clone, Debug)]
pub(super) struct VfxSystemInstance {
    pub asset: Arc<VfxSystemAsset>,
    pub position: DVec3,
    pub rotation: Quat,
    pub scale: f32,
    pub color_tint: [f32; 3],
    pub attached_entity: Option<EntityId>,
    pub age_s: f32,
    pub loops_completed: u32,
    pub alive: bool,
    pub emitter_states: Vec<VfxEmitterState>,
}

impl VfxSystemInstance {
    /// Advance the instance clock by `dt`, handle loop transitions, and return normalized age `[0, 1]`.
    pub(super) fn advance_clock(&mut self, dt: f32) -> f32 {
        let duration = self.asset.duration_s.max(0.01);
        self.age_s += dt;
        if self.age_s >= duration {
            self.loops_completed = self.loops_completed.saturating_add(1);
            self.alive = match self.asset.loop_behavior {
                LoopBehavior::Once => false,
                LoopBehavior::Infinite => true,
                LoopBehavior::Multiple(n) => self.loops_completed < n,
            };
            if self.alive {
                self.age_s %= duration;
                for es in &mut self.emitter_states {
                    if let VfxEmitterState::Sprite(s) = es {
                        s.next_burst = 0;
                    }
                }
            }
        }
        (self.age_s / duration).min(1.0)
    }
}

/// Shared per-instance frame context passed to emitter tick and GPU packet encoders.
#[derive(Clone, Copy)]
pub(super) struct EmitterTickContext {
    pub(super) position: DVec3,
    pub(super) rotation: Quat,
    pub(super) scale: f32,
    pub(super) color_tint: [f32; 3],
    pub(super) age_s: f32,
    pub(super) norm_age: f32,
    pub(super) alive: bool,
    pub(super) in_range: bool,
}

/// Keep the authored data alive even when the instance retires on its last burst.
pub(super) struct SpriteEmission {
    pub asset: Arc<VfxSystemAsset>,
    pub emitter_index: usize,
    pub slot: u16,
    pub origin: DVec3,
    pub ctx: EmitterTickContext,
    pub count: u32,
    pub seed: u32,
}

/// One set of admission, budget and RNG decisions for every projection of a step.
#[derive(Default)]
pub(super) struct FrameEmissions {
    pub dt: f32,
    pub reset_pool: bool,
    pub sprites: Vec<SpriteEmission>,
    pub lights: Vec<VfxDynamicLight>,
    pub requested_particles: u64,
    pub spawn_batches: usize,
}

impl FrameEmissions {
    pub(super) fn begin(&mut self, dt: f32) {
        self.dt = dt;
        self.sprites.clear();
        self.lights.clear();
        self.requested_particles = 0;
        self.spawn_batches = 0;
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RibbonSample {
    pub(super) base: DVec3,
    pub(super) tip: DVec3,
    pub(super) age_s: f32,
    pub(super) max_age_s: f32,
    pub(super) color_hdr: [f32; 4],
}

impl RibbonSample {
    #[inline]
    pub(super) fn new(base: DVec3, tip: DVec3, color_hdr: [f32; 4], max_age_s: f32) -> Self {
        Self {
            base,
            tip,
            age_s: 0.0,
            max_age_s: max_age_s.max(0.05),
            color_hdr,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RibbonTrailParams {
    pub(super) style: VfxRibbonStyle,
    pub(super) noise_erosion: f32,
    pub(super) uv_scroll: f32,
    pub(super) soft_fade_m: f32,
    pub(super) core_boost: f32,
}

impl RibbonTrailParams {
    pub(super) const fn with_defaults(
        style: VfxRibbonStyle,
        noise_erosion: f32,
        core_boost: f32,
    ) -> Self {
        Self {
            style,
            noise_erosion,
            uv_scroll: 2.5,
            soft_fade_m: 0.12,
            core_boost,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct RibbonTrail {
    pub(super) samples: VecDeque<RibbonSample>,
    pub(super) params: RibbonTrailParams,
}

#[derive(Clone, Debug)]
pub(super) struct LiveLightningArc {
    pub(super) points: Vec<DVec3>,
    pub(super) color_hdr: [f32; 4],
    pub(super) width: f32,
    pub(super) age_s: f32,
    pub(super) lifetime_s: f32,
    pub(super) seed: u32,
}

/// Entity-attached dual-edge ribbon sampler (mirrors UE Niagara `AnimNotifyState_Trail`
/// / `NiagaraDataInterfaceSkeletalMesh` socket trail with zero 1-frame lag).
#[derive(Clone, Copy, Debug)]
pub struct VfxAttachedRibbon {
    pub trail_id: u64,
    pub entity: EntityId,
    pub local_base: Vec3,
    pub local_tip: Vec3,
    pub color_hdr: [f32; 4],
    pub max_age_s: f32,
    pub style: VfxRibbonStyle,
    pub noise_erosion: f32,
    pub core_boost: f32,
    pub active: bool,
}

#[derive(Clone, Debug)]
pub(super) struct InstanceSlot {
    pub(super) generation: u32,
    pub(super) instance: Option<VfxSystemInstance>,
}
