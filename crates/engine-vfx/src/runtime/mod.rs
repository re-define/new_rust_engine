//! Runtime execution engine (`VfxWorld`), `VfxDataChannel` event bus, Catmull-Rom smooth
//! ribbon trail builder, jagged lightning arc generator, and `VfxFramePacket` compiler.

mod compile;
mod ribbons;
#[cfg(test)]
mod tests;
mod types;

use crate::asset::*;
use crate::gpu_types::*;
use compile::encode_spawn_batch;
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use std::collections::HashMap;
use types::{InstanceSlot, LiveLightningArc, RibbonTrail};

pub use types::{
    VfxAttachedRibbon, VfxBurstEvent, VfxDataChannel, VfxEmitterState, VfxInstanceHandle,
    VfxLightningEvent, VfxRibbonStyle, VfxSystemInstance,
};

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
        self.tick_instances(dt, camera_world_pos, &mut packet);
        packet.max_particle_life_remaining_s = self.max_particle_life_remaining_s;

        // 3. Age & tessellate ribbons and lightning arcs into camera-relative GPU quads.
        self.emit_ribbons_and_lightning(dt, camera_world_pos, &mut packet);

        packet
    }

    fn tick_instances(&mut self, dt: f32, camera_world_pos: DVec3, packet: &mut VfxFramePacket) {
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
            if !inst.alive {
                // Explicitly stopped instance: retire immediately without emitting a phantom frame.
                self.retire_active_slot(active_i);
                continue;
            }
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
                    self.tick_emitter(
                        slot_idx,
                        sys_id,
                        em_i,
                        dt,
                        camera_world_pos,
                        inst_pos,
                        inst_rot,
                        inst_scale,
                        inst_tint,
                        inst_age,
                        inst_alive,
                        norm_age,
                        packet,
                    );
                }
            }

            if self.slots[slot_idx].instance.as_ref().is_none_or(|i| !i.alive) {
                self.retire_active_slot(active_i);
            } else {
                active_i += 1;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tick_emitter(
        &mut self,
        slot_idx: usize,
        sys_id: VfxSystemId,
        em_i: usize,
        dt: f32,
        camera_world_pos: DVec3,
        inst_pos: DVec3,
        inst_rot: Quat,
        inst_scale: f32,
        inst_tint: [f32; 3],
        inst_age: f32,
        inst_alive: bool,
        norm_age: f32,
        packet: &mut VfxFramePacket,
    ) {
        let em = &self.assets[sys_id.0 as usize].emitters[em_i];
        let world_origin = inst_pos + (inst_rot * (em.local_offset * inst_scale)).as_dvec3();
        let rel_origin = (world_origin - camera_world_pos).as_vec3();

        match em.renderer {
            VfxRenderer::Light(light_spec) => {
                let mult = light_spec.intensity_curve.sample(norm_age);
                let intensity = light_spec.peak_intensity * mult * inst_scale;
                if intensity > 0.25 {
                    let lpos =
                        world_origin + (inst_rot * (light_spec.local_offset * inst_scale)).as_dvec3();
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
                    return;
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
                        + (inst_rot * (em.forces.attractor_offset * inst_scale)).as_dvec3();
                    (world_attractor - camera_world_pos).as_vec3()
                };
                let flags_w = u32::from(em.forces.ground_bounce_y.is_some())
                    | (u32::from(is_local) << 1)
                    | (u32::from(is_stateless) << 2);

                packet.emitters.push(GpuVfxEmitterDesc {
                    origin_scale: [rel_origin.x, rel_origin.y, rel_origin.z, inst_scale],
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

                if spawn_count > 0 && packet.spawns.len() < GPU_VFX_MAX_SPAWN_BATCHES as usize {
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

    pub fn active_instance_count(&self) -> usize {
        self.active_slots.len()
    }

    pub(super) fn next_seed(&mut self) -> u32 {
        self.rng_counter = self
            .rng_counter
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        self.rng_counter
    }
}
