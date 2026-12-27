use super::*;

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
        world.push_ribbon_sample(
            1,
            DVec3::new(0.0, 1.0, 0.0),
            DVec3::new(0.0, 2.2, 0.0),
            [8.0, 3.0, 0.5, 1.0],
            0.35,
            VfxRibbonStyle::BladeSlash,
            0.45,
            2.5,
        );
        world.push_ribbon_sample(
            1,
            DVec3::new(0.4, 1.0, 0.2),
            DVec3::new(1.1, 2.0, 0.6),
            [8.0, 3.0, 0.5, 1.0],
            0.35,
            VfxRibbonStyle::BladeSlash,
            0.45,
            2.5,
        );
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
        let packet = world.tick_and_compile(1.0 / 60.0, DVec3::new(8.0, 2.0, -68.0));
        assert!(packet.reset_pool);
        assert!(!packet.emitters.is_empty());
        assert!(!packet.spawns.is_empty());
        assert!(!packet.dynamic_lights.is_empty());
        assert!(packet.ribbon_quads.len() >= 14); // 4 Catmull-Rom blade quads + 10 lightning quads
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
        let _ = world.tick_and_compile(0.03, entity_pos);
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
        let _ = world.tick_and_compile(0.03, DVec3::ZERO);
        assert_eq!(world.active_instance_count(), 0);
    }
