//! Runtime execution engine (`VfxWorld`), `VfxDataChannel` event bus, Catmull-Rom smooth
//! ribbon trail builder, jagged lightning arc generator, and `VfxFramePacket` compiler.

mod compile;
mod ribbons;
#[cfg(test)]
mod tests;
mod types;

use crate::asset::{
    RibbonBlend, RibbonRendererSpec, ShapeLocation, VfxEmitterAsset, VfxRenderer, VfxSystemAsset,
    VfxSystemId,
};
use crate::gpu_types::{
    GPU_VFX_MAX_EMITTERS, GPU_VFX_MAX_PARTICLES, GPU_VFX_MAX_SPAWN_BATCHES,
    GPU_VFX_PERSISTENT_EMITTERS, VfxFramePacket,
};
use compile::{encode_dynamic_light, world_offset};
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use ribbons::push_ribbon_sample_into;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use types::{
    EmitterTickContext, FrameEmissions, InstanceSlot, LiveLightningArc, RibbonSample, RibbonTrail,
    RibbonTrailParams, SpriteEmission, SpriteEmitterState, VfxEmitterState, VfxSystemInstance,
};

pub use ribbons::VfxRibbonSample;
pub use types::{
    VfxAttachedRibbon, VfxBurstEvent, VfxDataChannel, VfxInstanceHandle, VfxLightningEvent,
    VfxRibbonStyle,
};

/// World-level UE6 Niagara VFX runtime resource (ECS `World::insert_resource(VfxWorld::new())`).
pub struct VfxWorld {
    assets: Vec<Arc<VfxSystemAsset>>,
    name_to_id: HashMap<String, VfxSystemId>,
    /// O(1) generational instance slot table.
    slots: Vec<InstanceSlot>,
    free_slots: Vec<u32>,
    /// Dense list of live slot indices for cache-friendly ticking.
    active_slots: Vec<u32>,
    /// Retired slots rejoin the FIFO tail, keeping live emitter indices exclusive.
    free_emitter_slots: VecDeque<u16>,
    /// Retired sprites can still have GPU particles reading their force and curve data.
    retiring_emitter_slots: Vec<(u16, f64)>,
    /// Upper bound (s) until the longest-lived spawned GPU particle expires.
    max_particle_life_remaining_s: f32,
    ribbons: HashMap<u64, RibbonTrail>,
    attached_ribbons: HashMap<u64, VfxAttachedRibbon>,
    lightning_arcs: Vec<LiveLightningArc>,
    pub channel: VfxDataChannel,
    next_ribbon_trail_id: u64,
    rng_counter: u32,
    clock_s: f64,
    needs_pool_reset: bool,
    frame: FrameEmissions,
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
            free_emitter_slots: (0..GPU_VFX_PERSISTENT_EMITTERS as u16).collect(),
            retiring_emitter_slots: Vec::new(),
            max_particle_life_remaining_s: 0.0,
            ribbons: HashMap::new(),
            attached_ribbons: HashMap::new(),
            lightning_arcs: Vec::new(),
            channel: VfxDataChannel::default(),
            next_ribbon_trail_id: 1u64 << 60,
            rng_counter: 0x9E37_79B9,
            clock_s: 0.0,
            needs_pool_reset: true,
            frame: FrameEmissions::default(),
        }
    }

    /// Replacing a named asset affects future spawns. Existing instances retain their
    /// corresponding emitter definitions and burst schedules until retirement.
    pub fn register_system(&mut self, mut asset: VfxSystemAsset) -> VfxSystemId {
        // Instances share this immutable schedule. Keep untriggerable NaNs after all
        // ordered times, including -NaN, so a cursor can stop at the first future burst.
        for em in &mut asset.emitters {
            em.spawn.bursts.sort_unstable_by(|(a, _), (b, _)| {
                a.is_nan().cmp(&b.is_nan()).then_with(|| a.total_cmp(b))
            });
        }
        if let Some(&existing) = self.name_to_id.get(&asset.name) {
            self.assets[existing.0 as usize] = Arc::new(asset);
            return existing;
        }
        let id = VfxSystemId(self.assets.len() as u32);
        self.name_to_id.insert(asset.name.clone(), id);
        self.assets.push(Arc::new(asset));
        id
    }

    /// Spawn a live VFX system instance at a world transform.
    /// Returns None for an unknown system or insufficient persistent GPU emitter slots.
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

    fn spawn_system_inner(
        &mut self,
        system: VfxSystemId,
        attached_entity: Option<EntityId>,
        position: DVec3,
        rotation: Quat,
        scale: f32,
        color_tint: [f32; 3],
    ) -> Option<VfxInstanceHandle> {
        let asset = Arc::clone(self.assets.get(system.0 as usize)?);
        let required = asset
            .emitters
            .iter()
            .filter(|em| matches!(em.renderer, VfxRenderer::Sprite(_)))
            .count();
        if !self.reserve_sprite_slots(required) {
            return None;
        }
        let scale = scale.max(0.01);
        let (slot_idx, generation) = self.alloc_instance_slot();
        let handle = VfxInstanceHandle::from_parts(slot_idx, generation);
        let emitter_states = asset
            .emitters
            .iter()
            .map(|em| match em.renderer {
                VfxRenderer::Sprite(_) => VfxEmitterState::Sprite(SpriteEmitterState {
                    spawn_accumulator: 0.0,
                    particles_until_s: 0.0,
                    next_burst: 0,
                    prev_origin: world_offset(position, rotation, em.local_offset, scale),
                    distance_accum: 0.0,
                    emitter_slot: self
                        .free_emitter_slots
                        .pop_front()
                        .expect("sprite budget reserved"),
                }),
                VfxRenderer::Ribbon(_) => {
                    let trail_id = self.next_ribbon_trail_id;
                    self.next_ribbon_trail_id = trail_id.wrapping_add(1);
                    VfxEmitterState::Ribbon { trail_id }
                }
                VfxRenderer::Light(_) => VfxEmitterState::Light,
            })
            .collect();
        self.slots[slot_idx as usize].instance = Some(VfxSystemInstance {
            asset,
            position,
            rotation,
            scale,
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

    fn reserve_sprite_slots(&mut self, required: usize) -> bool {
        if required <= self.free_emitter_slots.len() {
            return true;
        }
        // Reclaim lazily under pressure. The pending list is bounded by the slot count.
        self.retiring_emitter_slots.retain(|&(slot, until)| {
            if until > self.clock_s {
                return true;
            }
            self.free_emitter_slots.push_back(slot);
            false
        });
        required <= self.free_emitter_slots.len()
    }

    fn alloc_instance_slot(&mut self) -> (u32, u32) {
        if let Some(free) = self.free_slots.pop() {
            (free, self.slots[free as usize].generation)
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push(InstanceSlot {
                generation: 1,
                instance: None,
            });
            (idx, 1)
        }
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

    /// Convenience entry point for single-view consumers.
    pub fn tick_and_compile(&mut self, dt: f32, camera_world_pos: DVec3) -> VfxFramePacket {
        self.advance_frame(dt, camera_world_pos, &[]);
        self.compile_frame(camera_world_pos)
    }

    /// Advance once over the union of the requested simulation ranges. Project all
    /// cameras with `compile_frame` before mutating the world again.
    pub fn advance_frame(&mut self, dt: f32, primary: DVec3, additional_origins: &[DVec3]) {
        let dt = dt.clamp(0.0, 0.05);
        self.clock_s += f64::from(dt);
        self.frame.begin(dt);

        // Gameplay and animation publish events once per simulation step.
        let mut events = std::mem::take(&mut self.channel);
        for b in events.bursts.drain(..) {
            self.spawn_system(b.system, b.position, b.rotation, b.scale, b.color_tint);
        }
        for a in events.lightning_arcs.drain(..) {
            self.spawn_lightning_arc(a);
        }
        self.channel = events;

        self.max_particle_life_remaining_s = (self.max_particle_life_remaining_s - dt).max(0.0);

        self.tick_instances(primary, additional_origins);
        let has_ribbons = self.age_ribbons_and_lightning(dt);

        // Idle packets bypass the GPU pass, so reset on the next packet actually submitted.
        let has_work = has_ribbons
            || !self.frame.sprites.is_empty()
            || self.max_particle_life_remaining_s > 0.0;
        self.frame.reset_pool = has_work && self.needs_pool_reset;
        self.needs_pool_reset = !has_work;
    }

    fn tick_instances(&mut self, primary: DVec3, additional_origins: &[DVec3]) {
        let mut active_i = 0;
        while active_i < self.active_slots.len() {
            let slot_idx = self.active_slots[active_i];
            let mut inst = self.slots[slot_idx as usize]
                .instance
                .take()
                .expect("active VFX instance");
            if inst.alive {
                let norm_age = inst.advance_clock(self.frame.dt);
                let range_sq = f64::from(inst.asset.max_distance_m).powi(2);
                let in_range = |origin| inst.position.distance_squared(origin) <= range_sq;
                let ctx = EmitterTickContext {
                    position: inst.position,
                    rotation: inst.rotation,
                    scale: inst.scale,
                    color_tint: inst.color_tint,
                    age_s: inst.age_s,
                    norm_age,
                    alive: inst.alive,
                    in_range: in_range(primary) || additional_origins.iter().copied().any(in_range),
                };
                for (index, es) in inst.emitter_states.iter_mut().enumerate() {
                    self.tick_emitter(&inst.asset, index, es, &ctx);
                }
            }

            if inst.alive {
                self.slots[slot_idx as usize].instance = Some(inst);
                active_i += 1;
            } else {
                self.active_slots.swap_remove(active_i);
                self.retire_instance(slot_idx, inst);
            }
        }
    }

    fn retire_instance(&mut self, slot_idx: u32, inst: VfxSystemInstance) {
        for es in inst.emitter_states {
            let VfxEmitterState::Sprite(s) = es else {
                continue;
            };
            if s.particles_until_s > self.clock_s {
                self.retiring_emitter_slots
                    .push((s.emitter_slot, s.particles_until_s));
            } else {
                self.free_emitter_slots.push_back(s.emitter_slot);
            }
        }
        let slot = &mut self.slots[slot_idx as usize];
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free_slots.push(slot_idx);
    }

    fn tick_emitter(
        &mut self,
        asset: &Arc<VfxSystemAsset>,
        index: usize,
        es: &mut VfxEmitterState,
        ctx: &EmitterTickContext,
    ) {
        let em = &asset.emitters[index];
        let world_origin = world_offset(ctx.position, ctx.rotation, em.local_offset, ctx.scale);
        // Out-of-range culling must consume expired bursts and motion history.
        if !ctx.in_range {
            if let VfxEmitterState::Sprite(s) = es {
                s.advance_culled(&em.spawn, ctx.age_s, world_origin);
            }
            return;
        }

        match (em.renderer, es) {
            (VfxRenderer::Light(light_spec), VfxEmitterState::Light) => {
                if let Some(light) = encode_dynamic_light(light_spec, world_origin, ctx) {
                    self.frame.lights.push(light);
                }
            }
            (VfxRenderer::Sprite(_), VfxEmitterState::Sprite(s)) => {
                self.prepare_sprite(asset, index, s, world_origin, ctx);
            }
            (VfxRenderer::Ribbon(ribbon_spec), VfxEmitterState::Ribbon { trail_id }) => {
                self.emit_ribbon_emitter(em, ribbon_spec, *trail_id, world_origin, ctx);
            }
            _ => unreachable!("emitter state variant always matches immutable asset renderer"),
        }
    }

    fn prepare_sprite(
        &mut self,
        asset: &Arc<VfxSystemAsset>,
        emitter_index: usize,
        es: &mut SpriteEmitterState,
        world_origin: DVec3,
        ctx: &EmitterTickContext,
    ) {
        let em = &asset.emitters[emitter_index];
        if self.frame.sprites.len() >= GPU_VFX_MAX_EMITTERS as usize {
            es.advance_culled(&em.spawn, ctx.age_s, world_origin);
            return;
        }
        // cs_spawn writes the shared particle ring in parallel. Advance every emitter
        // even after exhaustion, but never visit a slot twice in one dispatch.
        let requested =
            es.spawn_count(&em.spawn, ctx.age_s, ctx.alive, world_origin, self.frame.dt);
        let remaining =
            u64::from(GPU_VFX_MAX_PARTICLES).saturating_sub(self.frame.requested_particles);
        self.frame.requested_particles += u64::from(requested);
        let count = if self.frame.spawn_batches < GPU_VFX_MAX_SPAWN_BATCHES as usize {
            requested.min(remaining as u32)
        } else {
            0
        };
        let seed = if count > 0 {
            self.frame.spawn_batches += 1;
            let max_life = em.max_lifetime_s();
            es.particles_until_s = es.particles_until_s.max(self.clock_s + f64::from(max_life));
            self.max_particle_life_remaining_s = self.max_particle_life_remaining_s.max(max_life);
            self.next_seed()
        } else {
            0
        };
        self.frame.sprites.push(SpriteEmission {
            asset: Arc::clone(asset),
            emitter_index,
            slot: es.emitter_slot,
            origin: world_origin,
            ctx: *ctx,
            count,
            seed,
        });
    }

    fn emit_ribbon_emitter(
        &mut self,
        em: &VfxEmitterAsset,
        ribbon_spec: RibbonRendererSpec,
        trail_id: u64,
        world_origin: DVec3,
        ctx: &EmitterTickContext,
    ) {
        let size_mult = em.size_over_life.sample(ctx.norm_age).max(0.01);
        let c = em.color_over_life.sample(ctx.norm_age);
        let color_hdr = [
            c[0] * ctx.color_tint[0],
            c[1] * ctx.color_tint[1],
            c[2] * ctx.color_tint[2],
            c[3],
        ];
        let (base, tip) = match em.shape {
            ShapeLocation::LineSegment { start, end } => (
                world_offset(world_origin, ctx.rotation, start, ctx.scale),
                world_offset(world_origin, ctx.rotation, end, ctx.scale),
            ),
            _ => {
                let half_w = 0.5 * ribbon_spec.width * size_mult * ctx.scale;
                let axis = ((ctx.rotation * Vec3::Y).normalize_or(Vec3::Y) * half_w).as_dvec3();
                (world_origin - axis, world_origin + axis)
            }
        };
        let style = match ribbon_spec.blend {
            RibbonBlend::Additive => VfxRibbonStyle::BladeSlash,
            RibbonBlend::AlphaBlend => VfxRibbonStyle::SmokeTrail,
        };
        push_ribbon_sample_into(
            &mut self.ribbons,
            trail_id,
            RibbonSample::new(base, tip, color_hdr, em.max_lifetime_s()),
            RibbonTrailParams {
                style,
                noise_erosion: ribbon_spec.noise_erosion,
                uv_scroll: ribbon_spec.uv_scroll_speed,
                soft_fade_m: ribbon_spec.soft_fade_m,
                core_boost: ribbon_spec.core_boost,
            },
        );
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
