//! Runtime execution engine (`VfxWorld`), `VfxDataChannel` event bus, Catmull-Rom smooth
//! ribbon trail builder, jagged lightning arc generator, and `VfxFramePacket` compiler.

use crate::asset::*;
use crate::gpu_types::*;
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use std::collections::{HashMap, VecDeque};

/// Opaque generational handle to a live spawned VFX system instance in `VfxWorld`.
/// Low 32 bits = slot index; high 32 bits = non-zero generation counter (O(1) lookup).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VfxInstanceHandle(pub u64);

impl VfxInstanceHandle {
    #[inline]
    fn from_parts(slot: u32, generation: u32) -> Self {
        Self((u64::from(generation) << 32) | u64::from(slot))
    }

    #[inline]
    fn parts(self) -> (usize, u32) {
        ((self.0 & 0xFFFF_FFFF) as usize, (self.0 >> 32) as u32)
    }
}

/// Ribbon shader styling selector (matches `niagara_render.slang`).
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

/// Per-emitter runtime accumulator inside a live `VfxSystemInstance`.
#[derive(Clone, Debug)]
pub struct VfxEmitterState {
    pub spawn_accumulator: f32,
    pub fired_bursts: Vec<bool>,
    pub prev_origin: DVec3,
    pub distance_accum: f32,
    /// Persistent GPU emitter constant table slot (`0..GPU_VFX_PERSISTENT_EMITTERS`)
    /// indexed by 64-byte GPU particles (`meta.x & 1023`).
    pub emitter_slot: u16,
    /// Stable internal ribbon trail ID used when `em.renderer` is `VfxRenderer::Ribbon`.
    pub ribbon_trail_id: u64,
}

/// Active spawned Niagara system instance in the world.
#[derive(Clone, Debug)]
pub struct VfxSystemInstance {
    pub handle: VfxInstanceHandle,
    pub system: VfxSystemId,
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

#[derive(Clone, Copy, Debug)]
struct RibbonSample {
    base: DVec3,
    tip: DVec3,
    age_s: f32,
    max_age_s: f32,
    color_hdr: [f32; 4],
}

#[derive(Clone, Debug)]
struct RibbonTrail {
    samples: VecDeque<RibbonSample>,
    style: VfxRibbonStyle,
    noise_erosion: f32,
    uv_scroll: f32,
    soft_fade_m: f32,
    core_boost: f32,
}

#[derive(Clone, Debug)]
struct LiveLightningArc {
    points: Vec<DVec3>,
    color_hdr: [f32; 4],
    width: f32,
    age_s: f32,
    lifetime_s: f32,
    seed: u32,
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
struct InstanceSlot {
    generation: u32,
    instance: Option<VfxSystemInstance>,
}

/// World-level UE6 Niagara VFX runtime resource (ECS `World::insert_resource(VfxWorld::new())`).
pub struct VfxWorld {
    assets: Vec<VfxSystemAsset>,
    name_to_id: HashMap<String, VfxSystemId>,
    /// O(1) generational instance slot table.
    slots: Vec<InstanceSlot>,
    free_slots: Vec<u32>,
    /// Dense list of live slot indices for cache-friendly ticking.
    active_slots: Vec<u32>,
    /// Pinned mask for the persistent 1024-slot GPU emitter constant table.
    emitter_slots_in_use: Box<[bool; GPU_VFX_PERSISTENT_EMITTERS as usize]>,
    next_emitter_slot: u16,
    /// Upper bound (s) until the longest-lived spawned GPU particle expires.
    max_particle_life_remaining_s: f32,
    ribbons: HashMap<u64, RibbonTrail>,
    attached_ribbons: HashMap<u64, VfxAttachedRibbon>,
    attached_ribbon_scratch: Vec<VfxAttachedRibbon>,
    lightning_arcs: Vec<LiveLightningArc>,
    pub channel: VfxDataChannel,
    next_ribbon_trail_id: u64,
    rng_counter: u32,
    clock_s: f32,
    needs_pool_reset: bool,
}

impl Default for VfxWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl VfxWorld {
    pub fn new() -> Self {
        Self {
            assets: Vec::new(),
            name_to_id: HashMap::new(),
            slots: Vec::new(),
            free_slots: Vec::new(),
            active_slots: Vec::new(),
            emitter_slots_in_use: Box::new([false; GPU_VFX_PERSISTENT_EMITTERS as usize]),
            next_emitter_slot: 0,
            max_particle_life_remaining_s: 0.0,
            ribbons: HashMap::new(),
            attached_ribbons: HashMap::new(),
            attached_ribbon_scratch: Vec::new(),
            lightning_arcs: Vec::new(),
            channel: VfxDataChannel::default(),
            next_ribbon_trail_id: 1u64 << 60,
            rng_counter: 0x9E37_79B9,
            clock_s: 0.0,
            needs_pool_reset: true,
        }
    }

    pub fn register_system(&mut self, asset: VfxSystemAsset) -> VfxSystemId {
        if let Some(&existing) = self.name_to_id.get(&asset.name) {
            self.assets[existing.0 as usize] = asset;
            return existing;
        }
        let id = VfxSystemId(self.assets.len() as u32);
        self.name_to_id.insert(asset.name.clone(), id);
        self.assets.push(asset);
        id
    }

    /// Spawn a live VFX system instance at a world transform.
    pub fn spawn_system(
        &mut self,
        system: VfxSystemId,
        position: DVec3,
        rotation: Quat,
        scale: f32,
        color_tint: [f32; 3],
    ) -> Option<VfxInstanceHandle> {
        self.spawn_system_inner(system, None, position, rotation, scale, color_tint)
    }

    /// Spawn a live VFX system instance attached to an ECS entity; its transform is kept
    /// synchronized automatically via [`Self::sync_attached_instances`] until the entity despawns.
    pub fn spawn_attached_system(
        &mut self,
        system: VfxSystemId,
        entity: EntityId,
        position: DVec3,
        rotation: Quat,
        scale: f32,
        color_tint: [f32; 3],
    ) -> Option<VfxInstanceHandle> {
        self.spawn_system_inner(system, Some(entity), position, rotation, scale, color_tint)
    }

    /// Allocate a FIFO ring slot in the persistent 1024-slot GPU emitter constant table,
    /// skipping pinned slots owned by currently active emitters so lingering particles from
    /// recently retired bursts retain intact curve/force constants for ~1000 subsequent spawns.
    fn alloc_emitter_slot(&mut self) -> u16 {
        let cap = GPU_VFX_PERSISTENT_EMITTERS as usize;
        for _ in 0..cap {
            let slot = self.next_emitter_slot as usize;
            self.next_emitter_slot = ((slot + 1) % cap) as u16;
            if !self.emitter_slots_in_use[slot] {
                self.emitter_slots_in_use[slot] = true;
                return slot as u16;
            }
        }
        // Saturated: fall back to advancing ring cursor.
        let slot = self.next_emitter_slot;
        self.next_emitter_slot = ((slot as usize + 1) % cap) as u16;
        slot
    }

    fn release_emitter_slots(&mut self, inst: &VfxSystemInstance) {
        for es in &inst.emitter_states {
            let slot = es.emitter_slot as usize;
            if slot < self.emitter_slots_in_use.len() {
                self.emitter_slots_in_use[slot] = false;
            }
        }
    }

    fn alloc_ribbon_trail_id(&mut self) -> u64 {
        let id = self.next_ribbon_trail_id;
        self.next_ribbon_trail_id = self.next_ribbon_trail_id.wrapping_add(1);
        id
    }

    fn spawn_system_inner(
        &mut self,
        system: VfxSystemId,
        attached_entity: Option<EntityId>,
        position: DVec3,
        rotation: Quat,
        scale: f32,
        color_tint: [f32; 3],
    ) -> Option<VfxInstanceHandle> {
        let emitter_specs: Vec<(usize, bool, bool)> = self
            .assets
            .get(system.0 as usize)?
            .emitters
            .iter()
            .map(|em| {
                (
                    em.spawn.bursts.len(),
                    matches!(em.renderer, VfxRenderer::Sprite(_)),
                    matches!(em.renderer, VfxRenderer::Ribbon(_)),
                )
            })
            .collect();
        let (slot_idx, generation) = if let Some(free) = self.free_slots.pop() {
            let s = &mut self.slots[free as usize];
            (free, s.generation)
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push(InstanceSlot {
                generation: 1,
                instance: None,
            });
            (idx, 1)
        };
        let handle = VfxInstanceHandle::from_parts(slot_idx, generation);
        let emitter_states = emitter_specs
            .into_iter()
            .map(|(n_bursts, is_sprite, is_ribbon)| VfxEmitterState {
                spawn_accumulator: 0.0,
                fired_bursts: vec![false; n_bursts],
                prev_origin: position,
                distance_accum: 0.0,
                emitter_slot: if is_sprite {
                    self.alloc_emitter_slot()
                } else {
                    u16::MAX
                },
                ribbon_trail_id: if is_ribbon {
                    self.alloc_ribbon_trail_id()
                } else {
                    0
                },
            })
            .collect();
        self.slots[slot_idx as usize].instance = Some(VfxSystemInstance {
            handle,
            system,
            position,
            rotation,
            scale: scale.max(0.01),
            color_tint,
            attached_entity,
            age_s: 0.0,
            loops_completed: 0,
            alive: true,
            emitter_states,
        });
        self.active_slots.push(slot_idx);
        Some(handle)
    }

    #[inline]
    fn get_instance_mut(&mut self, handle: VfxInstanceHandle) -> Option<&mut VfxSystemInstance> {
        let (idx, generation) = handle.parts();
        let slot = self.slots.get_mut(idx)?;
        if slot.generation != generation {
            return None;
        }
        slot.instance.as_mut()
    }

    fn retire_active_slot(&mut self, active_pos: usize) {
        let slot_idx = self.active_slots.swap_remove(active_pos);
        if let Some(inst) = self.slots[slot_idx as usize].instance.take() {
            self.release_emitter_slots(&inst);
        }
        let slot = &mut self.slots[slot_idx as usize];
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free_slots.push(slot_idx);
    }

    /// Synchronize transforms of all entity-attached VFX system instances with live ECS rows.
    /// Instances whose attached entity has despawned are cleanly stopped.
    pub fn sync_attached_instances(
        &mut self,
        mut lookup: impl FnMut(EntityId) -> Option<(DVec3, Quat)>,
    ) {
        for &slot_idx in &self.active_slots {
            if let Some(inst) = self.slots[slot_idx as usize].instance.as_mut()
                && let Some(entity) = inst.attached_entity
            {
                if let Some((pos, rot)) = lookup(entity) {
                    inst.position = pos;
                    inst.rotation = rot;
                } else {
                    inst.alive = false;
                }
            }
        }
    }

    /// Update transform of an active VFX instance in O(1) via its generational slot handle.
    pub fn set_instance_transform(
        &mut self,
        handle: VfxInstanceHandle,
        position: DVec3,
        rotation: Quat,
    ) {
        if let Some(inst) = self.get_instance_mut(handle) {
            inst.position = position;
            inst.rotation = rotation;
        }
    }

    /// Stop an active VFX instance in O(1) via its generational slot handle.
    pub fn stop_instance(&mut self, handle: VfxInstanceHandle) {
        if let Some(inst) = self.get_instance_mut(handle) {
            inst.alive = false;
        }
    }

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
    fn push_ribbon_sample_full(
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

    /// Advance all active Niagara systems, drain `VfxDataChannel` bursts/lightning, age ribbons,
    /// and compile a compact camera-relative `VfxFramePacket` for the GPU.
    pub fn tick_and_compile(&mut self, dt: f32, camera_world_pos: DVec3) -> VfxFramePacket {
        let dt = dt.clamp(0.0, 0.05);
        self.clock_s += dt;

        // 1. Drain DataChannel bursts & lightning arcs published by Gameplay / UAF Notifies.
        let bursts = std::mem::take(&mut self.channel.bursts);
        for b in bursts {
            self.spawn_system(b.system, b.position, b.rotation, b.scale, b.color_tint);
        }
        let arcs = std::mem::take(&mut self.channel.lightning_arcs);
        for a in arcs {
            self.spawn_lightning_arc(a);
        }

        self.max_particle_life_remaining_s = (self.max_particle_life_remaining_s - dt).max(0.0);

        let mut packet = VfxFramePacket {
            dt,
            time_s: self.clock_s,
            max_particle_life_remaining_s: self.max_particle_life_remaining_s,
            reset_pool: std::mem::take(&mut self.needs_pool_reset),
            ..Default::default()
        };

        // 2. Tick system instances, emit GPU emitter descriptors, spawn batches, and dynamic lights.
        let mut active_i = 0;
        while active_i < self.active_slots.len() {
            let slot_idx = self.active_slots[active_i] as usize;
            let Some(sys_id) = self.slots[slot_idx].instance.as_ref().map(|i| i.system) else {
                self.retire_active_slot(active_i);
                continue;
            };
            let Some(asset) = self.assets.get(sys_id.0 as usize) else {
                self.retire_active_slot(active_i);
                continue;
            };
            let duration = asset.duration_s.max(0.01);
            let loop_behavior = asset.loop_behavior;
            let max_dist_sq = (asset.max_distance_m as f64).powi(2);

            let inst = self.slots[slot_idx].instance.as_mut().unwrap();
            let prev_age = inst.age_s;
            inst.age_s += dt;
            if inst.age_s >= duration {
                match loop_behavior {
                    LoopBehavior::Once => {
                        inst.alive = false;
                    }
                    LoopBehavior::Infinite => {
                        inst.age_s %= duration;
                        inst.loops_completed += 1;
                        for es in &mut inst.emitter_states {
                            es.fired_bursts.fill(false);
                        }
                    }
                    LoopBehavior::Multiple(n) => {
                        inst.loops_completed += 1;
                        if inst.loops_completed >= n {
                            inst.alive = false;
                        } else {
                            inst.age_s %= duration;
                            for es in &mut inst.emitter_states {
                                es.fired_bursts.fill(false);
                            }
                        }
                    }
                }
            }

            let dist_sq = (inst.position - camera_world_pos).length_squared();
            let in_range = dist_sq <= max_dist_sq;
            let inst_pos = inst.position;
            let inst_rot = inst.rotation;
            let inst_scale = inst.scale;
            let inst_tint = inst.color_tint;
            let inst_age = inst.age_s;
            let inst_alive = inst.alive;
            let norm_age = (inst_age / duration).clamp(0.0, 1.0);

            let emitter_count = self.assets[sys_id.0 as usize].emitters.len();
            if !in_range {
                // Keep burst triggers and `prev_origin` synchronized while culled out of range so
                // approaching the system never dumps expired bursts or teleports `per_meter` spawns.
                for em_i in 0..emitter_count {
                    let local_off = self.assets[sys_id.0 as usize].emitters[em_i].local_offset;
                    let world_origin =
                        inst_pos + (inst_rot * (local_off * inst_scale)).as_dvec3();
                    let es = &mut self.slots[slot_idx].instance.as_mut().unwrap().emitter_states
                        [em_i];
                    for (bi, &(burst_t, _)) in self.assets[sys_id.0 as usize].emitters[em_i]
                        .spawn
                        .bursts
                        .iter()
                        .enumerate()
                    {
                        if inst_age >= burst_t {
                            es.fired_bursts[bi] = true;
                        }
                    }
                    es.prev_origin = world_origin;
                }
            } else if inst_alive || prev_age < duration {
                for em_i in 0..emitter_count {
                    let em = &self.assets[sys_id.0 as usize].emitters[em_i];
                    let world_origin =
                        inst_pos + (inst_rot * (em.local_offset * inst_scale)).as_dvec3();
                    let rel_origin = (world_origin - camera_world_pos).as_vec3();

                    match em.renderer {
                        VfxRenderer::Light(light_spec) => {
                            let mult = light_spec.intensity_curve.sample(norm_age);
                            let intensity = light_spec.peak_intensity * mult * inst_scale;
                            if intensity > 0.25 {
                                let lpos = world_origin
                                    + (inst_rot * (light_spec.local_offset * inst_scale))
                                        .as_dvec3();
                                packet.dynamic_lights.push(VfxDynamicLight {
                                    position: lpos.to_array(),
                                    color: [
                                        light_spec.color[0] * inst_tint[0],
                                        light_spec.color[1] * inst_tint[1],
                                        light_spec.color[2] * inst_tint[2],
                                    ],
                                    intensity,
                                    range: light_spec.range * inst_scale,
                                    radius: light_spec.radius * inst_scale,
                                });
                            }
                        }
                        VfxRenderer::Sprite(sprite_spec) => {
                            if packet.emitters.len() >= GPU_VFX_MAX_EMITTERS as usize {
                                continue;
                            }
                            let is_local = em.sim_space == SimSpace::Local;
                            let is_stateless = em.sim_target == SimTarget::Stateless;
                            let emitter_slot = self.slots[slot_idx]
                                .instance
                                .as_ref()
                                .unwrap()
                                .emitter_states[em_i]
                                .emitter_slot;
                            let vortex_axis = if is_local {
                                em.forces.vortex_axis.normalize_or_zero()
                            } else {
                                (inst_rot * em.forces.vortex_axis).normalize_or_zero()
                            };
                            let rel_attractor = if is_local {
                                em.forces.attractor_offset * inst_scale
                            } else {
                                let world_attractor = world_origin
                                    + (inst_rot * (em.forces.attractor_offset * inst_scale))
                                        .as_dvec3();
                                (world_attractor - camera_world_pos).as_vec3()
                            };
                            let flags_w = u32::from(em.forces.ground_bounce_y.is_some())
                                | (u32::from(is_local) << 1)
                                | (u32::from(is_stateless) << 2);

                            packet.emitters.push(GpuVfxEmitterDesc {
                                origin_scale: [
                                    rel_origin.x,
                                    rel_origin.y,
                                    rel_origin.z,
                                    inst_scale,
                                ],
                                rotation: inst_rot.to_array(),
                                gravity_drag: [
                                    em.forces.gravity.x,
                                    em.forces.gravity.y,
                                    em.forces.gravity.z,
                                    em.forces.drag,
                                ],
                                curl_ground: [
                                    em.forces.curl_strength,
                                    em.forces.curl_frequency,
                                    em.forces.curl_speed,
                                    em.forces
                                        .ground_bounce_y
                                        .map_or(-10000.0, |gy| gy - camera_world_pos.y as f32),
                                ],
                                vortex_axis_strength: [
                                    vortex_axis.x,
                                    vortex_axis.y,
                                    vortex_axis.z,
                                    em.forces.vortex_strength,
                                ],
                                attractor_pos_strength: [
                                    rel_attractor.x,
                                    rel_attractor.y,
                                    rel_attractor.z,
                                    em.forces.attractor_strength,
                                ],
                                bounce_render: [
                                    em.forces.bounce_restitution,
                                    sprite_spec.soft_fade_m,
                                    sprite_spec.velocity_stretch,
                                    sprite_spec.emissive_boost,
                                ],
                                render_flags: [
                                    sprite_spec.shape as u32,
                                    sprite_spec.blend as u32,
                                    sprite_spec.alignment as u32,
                                    flags_w,
                                ],
                                color_stops: em.color_over_life.stops,
                                size_stops: em.size_over_life.stops,
                                extra: [
                                    em.forces.vortex_pull_in,
                                    em.forces.attractor_radius.max(0.05),
                                    sprite_spec.ring_inner_ratio,
                                    sprite_spec.uv_scroll_speed,
                                ],
                                pad0: [f32::from_bits(u32::from(emitter_slot)), 0.0, 0.0, 0.0],
                                pad1: [0.0; 4],
                            });

                            // Compute total spawn count for this emitter this frame (bursts + rate + per-meter).
                            let es = &mut self.slots[slot_idx]
                                .instance
                                .as_mut()
                                .unwrap()
                                .emitter_states[em_i];
                            let mut spawn_count: u32 = 0;
                            for (bi, &(burst_t, count)) in em.spawn.bursts.iter().enumerate() {
                                if !es.fired_bursts[bi] && inst_age >= burst_t {
                                    es.fired_bursts[bi] = true;
                                    spawn_count = spawn_count.saturating_add(count);
                                }
                            }
                            if inst_alive && em.spawn.rate_per_sec > 0.0 {
                                es.spawn_accumulator += em.spawn.rate_per_sec * dt;
                                let whole = es.spawn_accumulator.floor() as u32;
                                es.spawn_accumulator -= whole as f32;
                                spawn_count = spawn_count.saturating_add(whole);
                            }
                            if inst_alive && em.spawn.per_meter > 0.0 {
                                let moved = (world_origin - es.prev_origin).length() as f32;
                                es.distance_accum += moved * em.spawn.per_meter;
                                let whole = es.distance_accum.floor() as u32;
                                es.distance_accum -= whole as f32;
                                spawn_count = spawn_count.saturating_add(whole.min(64));
                            }
                            es.prev_origin = world_origin;

                            if spawn_count > 0
                                && packet.spawns.len() < GPU_VFX_MAX_SPAWN_BATCHES as usize
                            {
                                let seed = self.next_seed();
                                let em = &self.assets[sys_id.0 as usize].emitters[em_i];
                                let max_life = em.lifetime_range[0].max(em.lifetime_range[1]).max(0.05);
                                self.max_particle_life_remaining_s =
                                    self.max_particle_life_remaining_s.max(max_life);
                                packet.spawns.push(encode_spawn_batch(
                                    u32::from(emitter_slot),
                                    spawn_count,
                                    em,
                                    inst_rot,
                                    inst_scale,
                                    inst_tint,
                                    seed,
                                ));
                            }
                        }
                        VfxRenderer::Ribbon(ribbon_spec) => {
                            let shape = em.shape;
                            let size_mult = em.size_over_life.sample(norm_age).max(0.01);
                            let c = em.color_over_life.sample(norm_age);
                            let color_hdr = [
                                c[0] * inst_tint[0],
                                c[1] * inst_tint[1],
                                c[2] * inst_tint[2],
                                c[3],
                            ];
                            let max_age_s = em.lifetime_range[1].max(em.lifetime_range[0]).max(0.05);
                            let (base, tip) = match shape {
                                ShapeLocation::LineSegment { start, end } => (
                                    world_origin + (inst_rot * (start * inst_scale)).as_dvec3(),
                                    world_origin + (inst_rot * (end * inst_scale)).as_dvec3(),
                                ),
                                _ => {
                                    let half_w = 0.5 * ribbon_spec.width * size_mult * inst_scale;
                                    let axis = (inst_rot * Vec3::Y).normalize_or(Vec3::Y) * half_w;
                                    (
                                        world_origin - axis.as_dvec3(),
                                        world_origin + axis.as_dvec3(),
                                    )
                                }
                            };
                            let style = match ribbon_spec.blend {
                                RibbonBlend::Additive => VfxRibbonStyle::BladeSlash,
                                RibbonBlend::AlphaBlend => VfxRibbonStyle::SmokeTrail,
                            };
                            let es = &mut self.slots[slot_idx]
                                .instance
                                .as_mut()
                                .unwrap()
                                .emitter_states[em_i];
                            let trail_id = es.ribbon_trail_id;
                            es.prev_origin = world_origin;
                            self.push_ribbon_sample_full(
                                trail_id,
                                base,
                                tip,
                                color_hdr,
                                max_age_s,
                                style,
                                ribbon_spec.noise_erosion,
                                ribbon_spec.uv_scroll_speed,
                                ribbon_spec.soft_fade_m,
                                ribbon_spec.core_boost,
                            );
                        }
                    }
                }
            }

            if self.slots[slot_idx].instance.as_ref().is_none_or(|i| !i.alive) {
                self.retire_active_slot(active_i);
            } else {
                active_i += 1;
            }
        }
        packet.max_particle_life_remaining_s = self.max_particle_life_remaining_s;

        // 3. Age & Catmull-Rom tessellate all active Ribbon trails into GPU quads!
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
                    let base0 = catmull_rom(s0.base, s1.base, s2.base, s3.base, t0) - camera_world_pos;
                    let tip0 = catmull_rom(s0.tip, s1.tip, s2.tip, s3.tip, t0) - camera_world_pos;
                    let base1 = catmull_rom(s0.base, s1.base, s2.base, s3.base, t1) - camera_world_pos;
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

        // 4. Age & emit camera-facing quads for crackling jagged lightning arcs!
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
                let side = seg_dir.cross(to_cam).normalize_or_zero() * (arc.width * 0.5 * (0.4 + 0.6 * fade));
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

        packet
    }

    pub fn active_instance_count(&self) -> usize {
        self.active_slots.len()
    }

    fn next_seed(&mut self) -> u32 {
        self.rng_counter = self
            .rng_counter
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        self.rng_counter
    }
}


mod compile;
use compile::{catmull_rom, encode_spawn_batch, hash_signed, lerp4};

#[cfg(test)]
mod tests;
