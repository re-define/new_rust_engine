//! Low-level GPU emitter, spawn-batch, and dynamic-light encoding helpers for VfxWorld.

use super::{VfxWorld, types::EmitterTickContext};
use crate::asset::{
    InitialVelocity, LightRendererSpec, ShapeLocation, SimSpace, SimTarget, SpriteRendererSpec,
    VfxEmitterAsset, VfxRenderer,
};
use crate::gpu_types::{GpuVfxEmitterDesc, GpuVfxSpawnBatch, VfxDynamicLight, VfxFramePacket};
use glam::{DVec3, Quat, Vec3};

impl VfxWorld {
    /// Project the most recent advance without consuming any simulation state.
    /// Every view uses the same persistent slots, spawn budget and random seeds.
    pub fn compile_frame(&self, camera_world_pos: DVec3) -> VfxFramePacket {
        let frame = &self.frame;
        let mut packet = VfxFramePacket {
            dt: frame.dt,
            time_s: self.clock_s as f32,
            max_particle_life_remaining_s: self.max_particle_life_remaining_s,
            reset_pool: frame.reset_pool,
            emitters: Vec::with_capacity(frame.sprites.len()),
            requested_particles: frame.requested_particles,
            spawns: Vec::with_capacity(frame.spawn_batches),
            dynamic_lights: frame.lights.clone(),
            ..Default::default()
        };
        for sprite in &frame.sprites {
            let em = &sprite.asset.emitters[sprite.emitter_index];
            let VfxRenderer::Sprite(spec) = em.renderer else {
                unreachable!("only sprite renderers reserve GPU emitter slots")
            };
            packet.emitters.push(encode_emitter(
                em,
                spec,
                sprite.slot,
                sprite.origin,
                &sprite.ctx,
                camera_world_pos,
            ));
            if sprite.count > 0 {
                packet.spawns.push(encode_spawn_batch(
                    sprite.slot,
                    sprite.count,
                    em,
                    sprite.seed,
                    &sprite.ctx,
                ));
            }
        }
        self.emit_ribbons_and_lightning(camera_world_pos, &mut packet);
        packet
    }
}

#[inline]
pub(super) fn world_offset(origin: DVec3, rotation: Quat, offset: Vec3, scale: f32) -> DVec3 {
    origin + (rotation * (offset * scale)).as_dvec3()
}

fn encode_emitter(
    em: &VfxEmitterAsset,
    sprite_spec: SpriteRendererSpec,
    emitter_slot: u16,
    world_origin: DVec3,
    ctx: &EmitterTickContext,
    camera_world_pos: DVec3,
) -> GpuVfxEmitterDesc {
    let rel_origin = (world_origin - camera_world_pos).as_vec3();
    let is_local = em.sim_space == SimSpace::Local;
    let is_stateless = em.sim_target == SimTarget::Stateless;
    let vortex_axis = if is_local {
        em.forces.vortex_axis.normalize_or_zero()
    } else {
        (ctx.rotation * em.forces.vortex_axis).normalize_or_zero()
    };
    let rel_attractor = if is_local {
        em.forces.attractor_offset * ctx.scale
    } else {
        let world_attractor = world_offset(
            world_origin,
            ctx.rotation,
            em.forces.attractor_offset,
            ctx.scale,
        );
        (world_attractor - camera_world_pos).as_vec3()
    };
    let flags_w = u32::from(em.forces.ground_bounce_y.is_some())
        | (u32::from(is_local) << 1)
        | (u32::from(is_stateless) << 2);

    GpuVfxEmitterDesc {
        origin_scale: [rel_origin.x, rel_origin.y, rel_origin.z, ctx.scale],
        rotation: ctx.rotation.to_array(),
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
                .map_or(-10000.0, |gy| (f64::from(gy) - camera_world_pos.y) as f32),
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
    }
}

fn encode_spawn_batch(
    emitter_slot: u16,
    count: u32,
    em: &VfxEmitterAsset,
    seed: u32,
    ctx: &EmitterTickContext,
) -> GpuVfxSpawnBatch {
    let scale = ctx.scale;
    let rot_for_space = if em.sim_space == SimSpace::Local {
        Quat::IDENTITY
    } else {
        ctx.rotation
    };
    let (shape_kind, shape_a, shape_b) = match em.shape {
        ShapeLocation::Point => (0u32, [0.0; 4], [0.0; 4]),
        ShapeLocation::Sphere {
            radius,
            surface_only,
        } => (
            1u32,
            [0.0, 0.0, 0.0, radius * scale],
            [0.0, 0.0, 0.0, if surface_only { 1.0 } else { 0.0 }],
        ),
        ShapeLocation::Ring { radius, thickness } => (
            2u32,
            [0.0, 1.0, 0.0, radius * scale],
            [0.0, 0.0, 0.0, thickness * scale],
        ),
        ShapeLocation::Cone { radius, height } => {
            (3u32, [0.0, height * scale, 0.0, radius * scale], [0.0; 4])
        }
        ShapeLocation::Box { half_extents } => {
            let e = half_extents * scale;
            (4u32, [e.x, e.y, e.z, 0.0], [0.0; 4])
        }
        ShapeLocation::LineSegment { start, end } => {
            let ws = rot_for_space * (start * scale);
            let we = rot_for_space * (end * scale);
            (5u32, [we.x, we.y, we.z, 0.0], [ws.x, ws.y, ws.z, 0.0])
        }
    };

    let (vel_kind, vel_dir_spread, speed_min, speed_max) = match em.velocity {
        InitialVelocity::Radial {
            speed_min,
            speed_max,
        } => (0u32, [0.0, 1.0, 0.0, 0.0], speed_min, speed_max),
        InitialVelocity::Directional {
            dir,
            spread_deg,
            speed_min,
            speed_max,
        } => {
            let wd = (rot_for_space * dir).normalize_or_zero();
            (
                1u32,
                [wd.x, wd.y, wd.z, spread_deg.to_radians()],
                speed_min,
                speed_max,
            )
        }
        InitialVelocity::Cone {
            axis,
            angle_deg,
            speed_min,
            speed_max,
        } => {
            let wa = (rot_for_space * axis).normalize_or_zero();
            (
                2u32,
                [wa.x, wa.y, wa.z, angle_deg.to_radians()],
                speed_min,
                speed_max,
            )
        }
        InitialVelocity::Tangential {
            axis,
            speed_min,
            speed_max,
            upward_boost,
        } => {
            let wa = (rot_for_space * axis).normalize_or_zero();
            (
                3u32,
                [wa.x, wa.y, wa.z, upward_boost * scale],
                speed_min,
                speed_max,
            )
        }
    };

    GpuVfxSpawnBatch {
        header: [u32::from(emitter_slot), count, shape_kind, vel_kind],
        shape_a,
        shape_b,
        vel_dir_spread,
        speed_life: [
            speed_min * scale,
            speed_max * scale,
            em.lifetime_range[0],
            em.lifetime_range[1],
        ],
        size_rot: [
            em.size_range[0] * scale,
            em.size_range[1] * scale,
            em.rotation_speed_range[0],
            em.rotation_speed_range[1],
        ],
        tint_seed: [
            ctx.color_tint[0],
            ctx.color_tint[1],
            ctx.color_tint[2],
            f32::from_bits(seed),
        ],
    }
}

pub(super) fn encode_dynamic_light(
    light_spec: LightRendererSpec,
    world_origin: DVec3,
    ctx: &EmitterTickContext,
) -> Option<VfxDynamicLight> {
    let mult = light_spec.intensity_curve.sample(ctx.norm_age);
    let intensity = light_spec.peak_intensity * mult * ctx.scale;
    if intensity > 0.25 {
        let lpos = world_offset(
            world_origin,
            ctx.rotation,
            light_spec.local_offset,
            ctx.scale,
        );
        Some(VfxDynamicLight {
            position: lpos.to_array(),
            color: [
                light_spec.color[0] * ctx.color_tint[0],
                light_spec.color[1] * ctx.color_tint[1],
                light_spec.color[2] * ctx.color_tint[2],
            ],
            intensity,
            range: light_spec.range * ctx.scale,
            radius: light_spec.radius * ctx.scale,
        })
    } else {
        None
    }
}
