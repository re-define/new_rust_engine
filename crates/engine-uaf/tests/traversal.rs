use engine_mover::{ModeId, MoverComponent, MoverInputCmd, TraversalKind, TraversalMotion};
use engine_uaf::{AnimationGraph, MotionBank};
use glam::{DVec3, Vec3};

use engine_assets::ColliderShape;
use engine_core::{
    EntityId,
    time::{EngineClock, FrameInput},
};
use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, QueryWorld};
use glam::Quat;

fn graph() -> &'static AnimationGraph {
    static BANK: std::sync::OnceLock<MotionBank> = std::sync::OnceLock::new();
    &BANK
        .get_or_init(|| {
            MotionBank::load_from_dir(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/motion"),
            )
            .unwrap()
        })
        .graph
}
fn arena(blocks: &[([f64; 3], [f32; 3])]) -> QueryWorld {
    let mut w = QueryWorld::default();
    let mut input = PhysicsInputBuffer::default();
    for (i, &(position, size)) in blocks.iter().enumerate() {
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(i as u32 + 1, 1),
            kind: BodyKind::Static,
            position: DVec3::from_array(position),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box {
                half_extents: size.map(|v| v * 0.5),
            }
            .into(),
            mass: 0.,
            friction: 0.5,
            restitution: 0.,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
    }
    w.sync_inputs(&input, 0);
    w
}
type Block = ([f64; 3], [f32; 3]);
const GROUND: Block = ([0., -0.1, 0.], [10., 0.2, 40.]);
const WALL: Block = ([0., 0.43, 4.], [4., 0.86, 0.45]);
fn walker() -> MoverComponent {
    MoverComponent::new(EntityId::new(0, 1), DVec3::ZERO, Quat::IDENTITY)
}
fn forward() -> MoverInputCmd {
    MoverInputCmd {
        move_intent: Vec3::Z,
        auto_traverse: true,
        ..Default::default()
    }
}

#[test]
fn automatic_vault_uses_collision_not_a_world_marker() {
    for hz in [24, 60, 144] {
        for z in [3., 5.3, 7.] {
            let scene = arena(&[GROUND, ([0., 0.43, z], WALL.1)]);
            let mut mover = walker();
            let mut clock = EngineClock::default();
            let mut vaults = 0;
            let mut landed = 0;
            for _ in 0..hz * 3 {
                let from = mover.state.position;
                let in_action = mover.state.traversal.is_some();
                let steps = clock.advance(FrameInput::offline(hz).unwrap()).steps;
                mover.simulate_with_motion(&forward(), Some(scene.view()), steps, Some(graph()));
                // A multi-step frame may also contain regular walking after landing.
                if in_action && (mover.state.traversal.is_some() || steps.count <= 1) {
                    let delta = mover.events.traversal_root.translation.as_dvec3();
                    assert!((mover.state.position - from).abs_diff_eq(delta, 1e-5));
                }
                if mover.events.vault_started {
                    vaults += 1;
                    let path = mover.state.traversal.unwrap().probe;
                    assert!(
                        (path.support.z - z).abs() < 0.3 && (path.support.y - 0.86).abs() < 0.01
                    );
                }
                if mover.events.landed {
                    landed += 1;
                }
            }
            assert_eq!((vaults, landed), (1, 1), "hz={hz} z={z} {:?}", mover.state);
            assert!(mover.state.grounded && mover.state.position.z > z + 1.);
        }
    }
}

#[test]
fn rejects_high_overhung_or_unsupported_obstacles_and_respects_jump() {
    let high = ([0., 1., 4.], [4., 2., 0.45]);
    let deep = ([0., 0.43, 6.], [4., 0.86, 4.5]);
    let ceiling = ([0., 2., 4.], [4., 0.3, 1.8]);
    let cliff = ([0., -0.1, 1.], [4., 0.2, 6.]);
    for blocks in [
        &[GROUND, high][..],
        &[GROUND, deep, ceiling],
        &[GROUND, WALL, ceiling],
        &[cliff, WALL],
    ] {
        let scene = arena(blocks);
        let mut mover = walker();
        let mut clock = EngineClock::default();
        for _ in 0..120 {
            mover.simulate_with_motion(
                &forward(),
                Some(scene.view()),
                clock.advance(FrameInput::BENCHMARK).steps,
                Some(graph()),
            );
            assert!(
                !mover.events.vault_started && !mover.events.mantle_started,
                "{blocks:?}"
            );
        }
        assert!(mover.state.position.z < 3.6);
    }
    let scene = arena(&[GROUND, WALL]);
    let mut mover = walker();
    mover.teleport(DVec3::Z * 2.4);
    let mut cmd = forward();
    cmd.jump_pressed = true;
    mover.simulate_with_motion(
        &cmd,
        Some(scene.view()),
        EngineClock::default().advance(FrameInput::BENCHMARK).steps,
        Some(graph()),
    );
    assert_eq!(mover.events.jump, 1);
    assert!(!mover.events.vault_started);
}

#[test]
fn slide_stays_low_under_a_beam_and_reexpands_only_when_clear() {
    let scene = arena(&[GROUND, ([0., 1.45, 4.], [3., 0.5, 5.])]);
    let mut mover = walker();
    let mut clock = EngineClock::default();
    let mut cmd = forward();
    let mut crawled = false;
    let mut exits = 0;
    for tick in 0..190 {
        cmd.slide_pressed = tick == 0;
        cmd.jump_pressed = tick == 54;
        mover.simulate_with_motion(
            &cmd,
            Some(scene.view()),
            clock.advance(FrameInput::BENCHMARK).steps,
            Some(graph()),
        );
        let z = mover.state.position.z;
        if (1.5..=6.5).contains(&z) {
            assert!(mover.sliding() && mover.body_offset().y <= 0.51);
            assert_eq!(mover.events.jump, 0);
            crawled |= mover.slide_phase() == Some(1.);
        }
        if mover.events.slide_ended {
            assert!(z > 6.5);
            exits += 1;
        }
    }
    assert!(
        crawled && exits == 1 && !mover.sliding() && mover.body_offset().y > 0.84,
        "{:?}",
        mover.state
    );
}

#[test]
fn broad_platform_mantles_to_the_top_instead_of_vaulting_past_it() {
    for height in [0.65, 1.1, 1.5] {
        let scene = arena(&[GROUND, ([0., height / 2., 6.], [4., height as f32, 4.])]);
        let mut mover = walker();
        let mut clock = EngineClock::default();
        let mut started = false;
        for _ in 0..160 {
            mover.simulate_with_motion(
                &forward(),
                Some(scene.view()),
                clock.advance(FrameInput::BENCHMARK).steps,
                Some(graph()),
            );
            assert!(!mover.events.vault_started);
            if mover.events.mantle_started {
                assert_eq!(mover.state.active_mode, ModeId::Mantling);
                let path = mover.state.traversal.unwrap().probe;
                assert!((path.end.y - height).abs() < 0.02);
                assert!(path.end.z > 4.3 && path.end.z < 5.);
                started = true;
            }
            if started && mover.state.grounded {
                break;
            }
        }
        assert!(
            started && mover.state.grounded && (mover.state.position.y - height).abs() < 0.01,
            "{:?}",
            mover.state
        );
        assert_eq!(mover.state.support, Some(EntityId::new(2, 1)));
    }
}

#[test]
fn a_slide_gate_is_not_a_ledge_and_a_split_deck_is_one_surface() {
    let mover = walker();
    let scene = arena(&[GROUND, ([0., 1.28, 1.8], [3., 0.22, 1.6])]);
    assert!(mover.probe_traversal(Vec3::Z, &scene.view(), 1.2).is_none());
    let tiled = arena(&[
        GROUND,
        ([0., 0.5, 1.51], [3., 1., 0.42]),
        ([0., 0.5, 2.72], [3., 1., 2.]),
    ]);
    let path = mover.probe_traversal(Vec3::Z, &tiled.view(), 1.2).unwrap();
    assert!(matches!(path.kind, TraversalKind::Mantle));
    assert_eq!(path.landing, EntityId::new(3, 1));
}

#[test]
fn vaulted_rail_and_floor_may_share_one_collision_mesh() {
    let mut scene = QueryWorld::default();
    let mut input = PhysicsInputBuffer::default();
    let shape = ColliderShape::Compound {
        parts: [GROUND, ([0., 0.43, 1.55], WALL.1)]
            .map(|(center, size)| {
                (
                    center.map(|x| x as f32),
                    Quat::IDENTITY.to_array(),
                    Box::new(ColliderShape::Box {
                        half_extents: size.map(|n| n / 2.),
                    }),
                )
            })
            .to_vec(),
    };
    input.spawn_bodies.push(PhysicsBodySpawn {
        entity: EntityId::new(2, 1),
        kind: BodyKind::Static,
        shape: shape.into(),
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        mass: 0.,
        friction: 0.6,
        restitution: 0.,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    scene.sync_inputs(&input, 0);
    let path = walker()
        .probe_traversal(Vec3::Z, &scene.view(), 1.3)
        .unwrap();
    assert!(matches!(path.kind, TraversalKind::Vault));
}

#[test]
fn can_vault_from_standstill_and_an_unloaded_landing_cancels_a_climb() {
    let scene = arena(&[GROUND, WALL]);
    let mut mover = walker();
    mover.teleport(DVec3::Z * 3.45);
    let mut clock = EngineClock::default();
    let step = |m: &mut MoverComponent, q: &QueryWorld, clock: &mut EngineClock| {
        m.simulate_with_motion(
            &forward(),
            Some(q.view()),
            clock.advance(FrameInput::BENCHMARK).steps,
            Some(graph()),
        );
    };
    step(&mut mover, &scene, &mut clock);
    assert!(mover.events.vault_started);
    for _ in 0..58 {
        step(&mut mover, &scene, &mut clock);
    }
    assert!(mover.state.position.z > 4.6 && mover.state.grounded);
    let mut scene = arena(&[GROUND, ([0., 0.6, 2.8], [4., 1.2, 3.])]);
    mover.teleport(DVec3::ZERO);
    for _ in 0..28 {
        step(&mut mover, &scene, &mut clock);
    }
    assert_eq!(mover.state.active_mode, ModeId::Mantling);
    let pos = mover.state.position;
    let mut batch = PhysicsInputBuffer::default();
    batch.remove_bodies.push(EntityId::new(2, 1));
    scene.sync_inputs(&batch, 1);
    step(&mut mover, &scene, &mut clock);
    assert_eq!(mover.state.active_mode, ModeId::Falling);
    assert!(mover.state.traversal.is_none() && mover.state.position.y < pos.y);
}

#[test]
fn clip_selection_previews_in_cost_order_and_warps_each_sync_point() {
    let mut mover = walker();
    mover.state.orientation = Quat::from_rotation_y(-0.81);
    for &(height, depth, kind, speed, expected) in &[
        (0.81, 0.39, TraversalKind::Vault, 3.2, "vault"),
        (1.01, 0.54, TraversalKind::Vault, 5.1, "vault_fast"),
        (1.08, 2.4, TraversalKind::Mantle, 3.1, "mantle"),
        (1.43, 4.1, TraversalKind::Mantle, 4.7, "mantle_high"),
    ] {
        let scene = arena(&[
            GROUND,
            (
                [0., height / 2., 1.35 + depth / 2.],
                [4., height as f32, depth as f32],
            ),
        ]);
        mover.state.velocity = Vec3::Z * speed;
        let probe = mover.probe_traversal(Vec3::Z, &scene.view(), 1.2).unwrap();
        assert_eq!(probe.kind, kind);
        assert!((probe.height - height as f32).abs() < 0.001);
        assert!((probe.thickness - depth as f32).abs() < 0.005);
        let path = graph().choose(&probe, &mut |_| true).unwrap();
        assert_eq!(graph().traversal_name(path.clip_id), Some(expected));
        let alternate = graph()
            .choose(&probe, &mut |candidate| candidate.clip_id != path.clip_id)
            .unwrap();
        assert_ne!(path.clip_id, alternate.clip_id);
        let sample = |phase| graph().sample(&path, phase).unwrap();
        assert!(sample(0.).translation.length() < 0.0001);
        assert!((sample(1.).yaw_delta - 0.81).abs() < 0.0001);
        assert!((probe.start + sample(1.).translation.as_dvec3()).distance(probe.end) < 0.0001);
        let [a, b] = if kind == TraversalKind::Vault {
            [0.31, 0.65]
        } else {
            [0.27, 0.61]
        };
        for marker in [a, b] {
            let before = sample(marker - 0.00001);
            let after = sample(marker + 0.00001);
            assert!(before.translation.distance(after.translation) < 0.001);
            assert!((before.yaw_delta - after.yaw_delta).abs() < 0.001);
        }
        assert!(sample(b).translation.y >= probe.height);
        assert!(sample(a).translation.z <= probe.face - probe.radius);
    }
}

#[test]
fn an_obstruction_inserted_after_selection_cannot_be_warped_through() {
    let blocks = [GROUND, ([0., 0.43, 1.6], WALL.1)];
    let scene = arena(&blocks);
    let mut m = walker();
    let mut clock = EngineClock::default();
    let mut step = |m: &mut MoverComponent, s: &QueryWorld| {
        m.simulate_with_motion(
            &forward(),
            Some(s.view()),
            clock.advance(FrameInput::BENCHMARK).steps,
            Some(graph()),
        );
    };
    for _ in 0..7 {
        step(&mut m, &scene);
    }
    assert!(m.state.traversal.is_some());
    let blocked = arena(&[blocks[0], blocks[1], ([0., 2., 2.34], [4., 4., 0.18])]);
    for _ in 0..50 {
        step(&mut m, &blocked);
        assert!(m.state.position.z < 2.0);
    }
    assert!(m.state.traversal.is_none());
}

#[test]
fn no_animation_provider_means_no_automatic_displacement() {
    let scene = arena(&[GROUND, WALL]);
    let mut m = walker();
    let mut clock = EngineClock::default();
    for _ in 0..120 {
        m.simulate_frame(
            &forward(),
            Some(scene.view()),
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(m.state.traversal.is_none());
    }
    assert!(m.state.position.z > 3.4 && m.state.position.z < 3.5);
}
