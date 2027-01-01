use super::*;
use crate::asset::{EmitterSpawn, LightRendererSpec, SimSpace, SimTarget, SpriteRendererSpec};

fn test_burst_and_light_system() -> VfxSystemAsset {
    VfxSystemAsset::new("TestBurstAndLight", 1.2)
        .with_emitter(VfxEmitterAsset {
            name: "Sparks".into(),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 24)],
                ..Default::default()
            },
            renderer: VfxRenderer::Sprite(SpriteRendererSpec::default()),
            ..Default::default()
        })
        .with_emitter(VfxEmitterAsset {
            name: "Flash".into(),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 1)],
                ..Default::default()
            },
            renderer: VfxRenderer::Light(LightRendererSpec {
                color: [1.0, 0.7, 0.3],
                peak_intensity: 120.0,
                range: 8.0,
                ..Default::default()
            }),
            ..Default::default()
        })
}

#[test]
fn vfx_world_spawns_bursts_ribbons_and_dynamic_lights() {
    let mut world = VfxWorld::new();
    let slam = world.register_system(test_burst_and_light_system());
    world.channel.publish_burst(VfxBurstEvent {
        system: slam,
        position: DVec3::new(10.0, 0.16, -70.0),
        rotation: Quat::IDENTITY,
        scale: 1.0,
        color_tint: [1.0, 1.0, 1.0],
    });
    world.push_ribbon_sample(VfxRibbonSample {
        trail_id: 1,
        base: DVec3::new(0.0, 1.0, 0.0),
        tip: DVec3::new(0.0, 2.2, 0.0),
        color_hdr: [8.0, 3.0, 0.5, 1.0],
        max_age_s: 0.35,
        style: VfxRibbonStyle::BladeSlash,
        noise_erosion: 0.45,
        core_boost: 2.5,
    });
    world.push_ribbon_sample(VfxRibbonSample {
        trail_id: 1,
        base: DVec3::new(0.4, 1.0, 0.2),
        tip: DVec3::new(1.1, 2.0, 0.6),
        color_hdr: [8.0, 3.0, 0.5, 1.0],
        max_age_s: 0.35,
        style: VfxRibbonStyle::BladeSlash,
        noise_erosion: 0.45,
        core_boost: 2.5,
    });
    world.channel.publish_lightning(VfxLightningEvent {
        start: DVec3::new(0.0, 1.0, 0.0),
        end: DVec3::new(3.0, 1.5, 1.0),
        color_hdr: [2.0, 8.0, 16.0, 1.0],
        width: 0.18,
        jitter_m: 0.35,
        segments: 10,
        lifetime_s: 0.15,
        seed: 42,
    });
    let front = DVec3::new(0.0, 1.0, -5.0);
    let back = DVec3::new(0.0, 1.0, 5.0);
    world.advance_frame(1.0 / 60.0, front, &[back]);
    let seed = world.rng_counter;
    let packet = world.compile_frame(front);
    assert!(packet.reset_pool);
    assert!(!packet.emitters.is_empty());
    assert!(!packet.spawns.is_empty());
    assert!(!packet.dynamic_lights.is_empty());
    assert!(packet.ribbon_quads.len() >= 14); // 4 Catmull-Rom blade quads + 10 lightning quads
    let other = world.compile_frame(back);
    assert_eq!(world.rng_counter, seed);
    assert_eq!(world.active_instance_count(), 1);
    assert_eq!(other.time_s, packet.time_s);
    assert_eq!(other.requested_particles, 24);
    assert_eq!(
        bytemuck::bytes_of(&other.spawns[0]),
        bytemuck::bytes_of(&packet.spawns[0])
    );
    assert_eq!(other.emitters[0].origin_scale[2], -75.);
    assert_eq!(other.ribbon_quads[0].p0_u0[2], -4.8);
    assert_eq!(
        other.ribbon_quads[0].p0_u0[3],
        packet.ribbon_quads[0].p0_u0[3]
    );
    let lightning_side = |view: &VfxFramePacket| {
        let segment = view.ribbon_quads[4];
        Vec3::from_slice(&segment.p1_u1) - Vec3::from_slice(&segment.p0_u0)
    };
    assert!(lightning_side(&packet).dot(lightning_side(&other)) < 0.);
    let next = world.tick_and_compile(1.0 / 60.0, front);
    assert!(next.spawns.is_empty());
    assert_eq!(world.active_instance_count(), 1);
}

#[test]
fn ribbon_renderer_local_space_attached_sync_and_out_of_range_burst_guard() {
    let mut world = VfxWorld::new();
    let ribbon_sys = world.register_system(
        VfxSystemAsset::new("RibbonAndLocal", 2.0)
            .with_emitter(VfxEmitterAsset {
                name: "Trail".into(),
                renderer: VfxRenderer::Ribbon(RibbonRendererSpec {
                    width: 0.6,
                    ..Default::default()
                }),
                ..Default::default()
            })
            .with_emitter(VfxEmitterAsset {
                name: "LocalStateless".into(),
                sim_space: SimSpace::Local,
                sim_target: SimTarget::Stateless,
                spawn: EmitterSpawn {
                    bursts: vec![(0.05, 16)],
                    per_meter: 10.0,
                    ..Default::default()
                },
                ..Default::default()
            }),
    );

    let ent = EntityId {
        index: 9,
        generation: 1,
    };
    let handle = world
        .spawn_attached_system(ribbon_sys, ent, DVec3::ZERO, Quat::IDENTITY, 1.0, [1.0; 3])
        .unwrap();

    // 1. Out of range (> 120m): burst at 0.05s expires silently & prev_origin updates.
    let mut entity_pos = DVec3::new(0.0, 0.0, 0.0);
    for step in 0..4 {
        entity_pos.x = step as f64 * 5.0;
        world.sync_attached_instances(|e| (e == ent).then_some((entity_pos, Quat::IDENTITY)));
        let p = world.tick_and_compile(0.03, DVec3::new(500.0, 0.0, 0.0));
        assert!(p.spawns.is_empty());
    }

    // 2. Camera approaches immediately: expired burst MUST NOT explode and prev_origin
    //    has already caught up so per_meter does not see a 15m teleport spike.
    let p_near = world.tick_and_compile(0.03, entity_pos);
    assert!(
        p_near.spawns.is_empty(),
        "expired out-of-range burst must not dump on approach"
    );
    assert_eq!(p_near.emitters.len(), 1);
    let flags = p_near.emitters[0].render_flags[3];
    assert_ne!(flags & (1 << 1), 0, "SimSpace::Local flag bit must be set");
    assert_ne!(
        flags & (1 << 2),
        0,
        "SimTarget::Stateless flag bit must be set"
    );
    assert!(
        p_near.emitters[0].pad0[0].to_bits() < GPU_VFX_PERSISTENT_EMITTERS,
        "persistent emitter_slot must be in bounds"
    );

    // 3. Moving the attached entity emits VfxRenderer::Ribbon quads!
    entity_pos.x += 1.0;
    world.sync_attached_instances(|e| (e == ent).then_some((entity_pos, Quat::IDENTITY)));
    let p_move = world.tick_and_compile(0.03, entity_pos);
    assert!(
        !p_move.ribbon_quads.is_empty(),
        "VfxRenderer::Ribbon emitter must produce ribbon quads as it moves"
    );

    // 4. Despawning attached entity stops the attached VFX instance and increments slot generation.
    world.sync_attached_instances(|_| None);
    world.tick_and_compile(0.03, entity_pos);
    assert_eq!(world.active_instance_count(), 0);
    // Re-spawning reuses the freed slot with a higher generation; stale handle cannot mutate it.
    let handle2 = world
        .spawn_system(ribbon_sys, DVec3::X * 3.0, Quat::IDENTITY, 1.0, [1.0; 3])
        .unwrap();
    assert_ne!(handle, handle2);
    world.set_instance_transform(handle, DVec3::Y * 99.0, Quat::IDENTITY);
    world.stop_instance(handle);
    assert_eq!(world.active_instance_count(), 1);
    world.stop_instance(handle2);
    world.tick_and_compile(0.03, DVec3::ZERO);
    assert_eq!(world.active_instance_count(), 0);
}

fn spawn_at_origin(world: &mut VfxWorld, id: VfxSystemId) -> Option<VfxInstanceHandle> {
    world.spawn_system(id, DVec3::ZERO, Quat::IDENTITY, 1.0, [1.0; 3])
}

#[test]
fn unordered_bursts_keep_independent_cursors_across_culling_and_loop_boundaries() {
    let mut world = VfxWorld::new();
    let mut asset = VfxSystemAsset::new("cycles", 0.125).with_emitter(VfxEmitterAsset {
        spawn: EmitterSpawn {
            bursts: vec![
                (0.0625, 4),
                (-f32::NAN, 100),
                (0.09375, 9),
                (0., 3),
                (0.0625, 7),
            ],
            ..Default::default()
        },
        ..Default::default()
    });
    asset.loop_behavior = crate::asset::LoopBehavior::Infinite;
    let id = world.register_system(asset);
    let step = |world: &mut VfxWorld, camera| {
        world
            .tick_and_compile(0.03125, camera)
            .spawns
            .into_iter()
            .map(|batch| (batch.header[0], batch.header[1]))
            .collect::<Vec<_>>()
    };
    spawn_at_origin(&mut world, id).unwrap();
    assert_eq!(step(&mut world, DVec3::ZERO), [(0, 3)]);
    spawn_at_origin(&mut world, id).unwrap();
    assert_eq!(step(&mut world, DVec3::ZERO), [(0, 11), (1, 3)]);
    assert!(step(&mut world, DVec3::X * 500.).is_empty());
    assert_eq!(step(&mut world, DVec3::ZERO), [(0, 3), (1, 9)]);
    assert_eq!(step(&mut world, DVec3::ZERO), [(1, 3)]);
    assert_eq!(step(&mut world, DVec3::ZERO), [(0, 11)]);
}

#[test]
fn ground_plane_stays_aligned_with_emitter_at_large_camera_heights() {
    let mut world = VfxWorld::new();
    let height = 16_777_216.0;
    let id = world.register_system(VfxSystemAsset::new("bounce", 1.0).with_emitter(
        VfxEmitterAsset {
            forces: crate::asset::ForceModules {
                ground_bounce_y: Some(height),
                attractor_offset: Vec3::Y * 0.125,
                ..Default::default()
            },
            ..Default::default()
        },
    ));
    let origin = DVec3::Y * f64::from(height);
    world
        .spawn_system(id, origin, Quat::IDENTITY, 1.0, [1.0; 3])
        .unwrap();
    world.advance_frame(0.01, DVec3::ZERO, &[origin]);
    for offset in [0.25, -0.5] {
        let packet = world.compile_frame(origin + DVec3::Y * offset);
        let emitter = &packet.emitters[0];
        assert_eq!(emitter.origin_scale[1], -offset as f32);
        assert_eq!(emitter.curl_ground[3], emitter.origin_scale[1]);
        assert_eq!(emitter.attractor_pos_strength[1], 0.125 - offset as f32);
    }
}

#[test]
fn slot_reservation_is_atomic_and_respects_lingering_gpu_particles() {
    let mut world = VfxWorld::new();
    let burst = world.register_system(VfxSystemAsset::new("burst", 0.01).with_emitter(
        VfxEmitterAsset {
            lifetime_range: [0.08; 2],
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 1)],
                ..Default::default()
            },
            ..Default::default()
        },
    ));
    let mut bulk = VfxSystemAsset::new("bulk", 2.0);
    bulk.emitters = vec![VfxEmitterAsset::default(); GPU_VFX_PERSISTENT_EMITTERS as usize - 1];
    let bulk = world.register_system(bulk);
    let pair = world.register_system(
        VfxSystemAsset::new("pair", 1.0)
            .with_emitter(VfxEmitterAsset::default())
            .with_emitter(VfxEmitterAsset::default()),
    );
    spawn_at_origin(&mut world, burst).unwrap();
    assert_eq!(world.tick_and_compile(0.02, DVec3::ZERO).spawns.len(), 1);
    spawn_at_origin(&mut world, bulk).unwrap();
    assert!(spawn_at_origin(&mut world, burst).is_none());
    world.tick_and_compile(0.05, DVec3::ZERO);
    assert!(spawn_at_origin(&mut world, burst).is_none());
    world.tick_and_compile(0.05, DVec3::ZERO);
    assert!(spawn_at_origin(&mut world, pair).is_none());
    assert!(spawn_at_origin(&mut world, burst).is_some());
    assert_eq!(world.active_instance_count(), 2);
}

#[test]
fn re_registration_preserves_live_layout_and_offset_is_not_motion() {
    let mut world = VfxWorld::new();
    let id = world.register_system(VfxSystemAsset::new("trail", 1.0).with_emitter(
        VfxEmitterAsset {
            local_offset: Vec3::X * 3.0,
            spawn: EmitterSpawn {
                per_meter: 2.0,
                ..Default::default()
            },
            ..Default::default()
        },
    ));
    assert!(!world.tick_and_compile(0.01, DVec3::ZERO).has_gpu_work());
    let old = spawn_at_origin(&mut world, id).unwrap();
    let replacement = VfxSystemAsset::new("trail", 1.0)
        .with_emitter(VfxEmitterAsset::default())
        .with_emitter(VfxEmitterAsset::default());
    assert_eq!(world.register_system(replacement), id);
    spawn_at_origin(&mut world, id).unwrap();
    let first = world.tick_and_compile(0.01, DVec3::ZERO);
    assert!(first.reset_pool);
    assert_eq!(first.emitters.len(), 3);
    assert!(first.spawns.is_empty());
    world.set_instance_transform(old, DVec3::Y, Quat::IDENTITY);
    let moved = world.tick_and_compile(0.01, DVec3::ZERO);
    assert!(!moved.reset_pool);
    assert_eq!(moved.spawns[0].header[1], 2);
}

#[test]
fn descriptor_budget_culling_does_not_replay_bursts_or_motion() {
    let mut world = VfxWorld::new();
    let mut bulk = VfxSystemAsset::new("bulk", 1.0);
    bulk.emitters = vec![VfxEmitterAsset::default(); GPU_VFX_MAX_EMITTERS as usize];
    let bulk = world.register_system(bulk);
    let queued = world.register_system(VfxSystemAsset::new("queued", 1.0).with_emitter(
        VfxEmitterAsset {
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 10)],
                per_meter: 1.0,
                ..Default::default()
            },
            ..Default::default()
        },
    ));
    let first = spawn_at_origin(&mut world, bulk).unwrap();
    let last = spawn_at_origin(&mut world, queued).unwrap();
    world.set_instance_transform(last, DVec3::X * 10.0, Quat::IDENTITY);
    let full = world.tick_and_compile(0.01, DVec3::ZERO);
    assert_eq!(full.emitters.len(), GPU_VFX_MAX_EMITTERS as usize);
    world.stop_instance(first);
    let resumed = world.tick_and_compile(0.01, DVec3::ZERO);
    assert_eq!(resumed.emitters.len(), 1);
    assert!(resumed.spawns.is_empty());
}

#[test]
fn sprite_batches_share_one_ring_without_replaying_excess_on_the_next_frame() {
    let mut world = VfxWorld::new();
    let mut system = VfxSystemAsset::new("spill", 1.0);
    for count in [GPU_VFX_MAX_PARTICLES - 7, u32::MAX, 11] {
        system = system.with_emitter(VfxEmitterAsset {
            spawn: EmitterSpawn {
                bursts: vec![(0., count), (0.05, 5)],
                ..Default::default()
            },
            ..Default::default()
        });
    }
    let id = world.register_system(system);
    spawn_at_origin(&mut world, id).unwrap();
    let first = world.tick_and_compile(0.03125, DVec3::ZERO);
    let batches = |packet: &VfxFramePacket| {
        packet
            .spawns
            .iter()
            .map(|batch| (batch.header[0], batch.header[1]))
            .collect::<Vec<_>>()
    };
    assert_eq!(first.emitters.len(), 3);
    assert_eq!(
        first.requested_particles,
        u64::from(GPU_VFX_MAX_PARTICLES) + u64::from(u32::MAX) + 4
    );
    assert_eq!(batches(&first), [(0, GPU_VFX_MAX_PARTICLES - 7), (1, 7)]);
    let next = world.tick_and_compile(0.03125, DVec3::ZERO);
    assert_eq!(next.requested_particles, 15);
    assert_eq!(batches(&next), [(0, 5), (1, 5), (2, 5)]);
}

#[test]
fn large_distance_spike_cannot_leak_into_stationary_frames() {
    let mut world = VfxWorld::new();
    let system = VfxSystemAsset::new("stride", 1.0).with_emitter(VfxEmitterAsset {
        spawn: EmitterSpawn {
            per_meter: 1.0e10,
            ..Default::default()
        },
        ..Default::default()
    });
    let id = world.register_system(system);
    let handle = spawn_at_origin(&mut world, id).unwrap();
    world.set_instance_transform(handle, DVec3::X, Quat::IDENTITY);
    assert_eq!(
        world.tick_and_compile(0.03125, DVec3::ZERO).spawns[0].header[1],
        64
    );
    assert!(
        world
            .tick_and_compile(0.03125, DVec3::ZERO)
            .spawns
            .is_empty()
    );
}
