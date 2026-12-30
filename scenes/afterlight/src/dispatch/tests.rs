use super::route::{
    CURB_WAIT_M, CrosswalkPlan, OUTER_LANE_M, PedMode, SIDEWALK_Y, UrbanPedestrian,
};
use crate::traffic::{BLOCK_PITCH_M, CROSSWALK_OFFSET_M, Dir, TrafficBoard, Z_ORIGIN_M};
use engine_sim::authoring::{
    BodyKind, ColliderShape, EngineClock, EntityId, FrameInput, FrameTime, MoverComponent,
    PhysicsBodySpawn, PhysicsInputBuffer, QueryWorld,
};
use engine_sim::{AgentBehavior, AgentUpdate};
use glam::{DVec3, Quat, Vec3};
use std::sync::Arc;

#[test]
fn urban_pedestrians_cross_road_and_climb_opposite_sidewalk_curb_without_sticking() {
    let mut qworld = QueryWorld::default();
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.push(PhysicsBodySpawn {
        entity: EntityId::new(1000, 1),
        position: DVec3::new(0.0, -0.25, 0.0),
        rotation: Quat::IDENTITY,
        kind: BodyKind::Static,
        shape: ColliderShape::Box {
            half_extents: [640.0, 0.25, 640.0],
        }
        .into(),
        mass: 0.0,
        friction: 0.8,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });
    for (idx, bx) in [-1i32, 0i32].into_iter().enumerate() {
        let cx = bx as f64 * BLOCK_PITCH_M + BLOCK_PITCH_M * 0.5;
        let cz = Z_ORIGIN_M + BLOCK_PITCH_M * 0.5;
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: EntityId::new(1001 + idx as u32, 1),
            position: DVec3::new(cx, SIDEWALK_Y * 0.5, cz),
            rotation: Quat::IDENTITY,
            kind: BodyKind::Static,
            shape: ColliderShape::Box {
                half_extents: [42.84, (SIDEWALK_Y * 0.5) as f32, 42.84],
            }
            .into(),
            mass: 0.0,
            friction: 0.8,
            restitution: 0.0,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
    }
    qworld.sync_inputs(&input, 1);
    let view = qworld.view();

    let board = Arc::new(TrafficBoard::default());
    let at = (0, 0);
    let start = UrbanPedestrian::sidewalk_point(at, Dir::South, CROSSWALK_OFFSET_M, 1, CURB_WAIT_M);
    let target =
        UrbanPedestrian::sidewalk_point(at, Dir::South, CROSSWALK_OFFSET_M, -1, CURB_WAIT_M + 0.35);

    let entity = EntityId::new(1, 1);
    let mut mover = MoverComponent::new(entity, start, Quat::IDENTITY);
    mover.capsule_radius = 0.34;
    mover.capsule_half_height = 0.45;
    mover.max_step_height = 0.28;

    let mut ped = UrbanPedestrian {
        board: Arc::clone(&board),
        mode: PedMode::Crossing(CrosswalkPlan {
            at,
            crosswalk_side: Dir::South,
            cross_dir: Dir::East,
            target_pos: target,
            next_dir: Dir::South,
            next_side: -1,
            lane: OUTER_LANE_M,
        }),
        walk_speed: 0.96,
        hurry_speed: 2.35,
        is_jogger: false,
        rng_state: 42,
        last_progress_pos: start,
        stuck_s: 0.0,
    };

    let mut clock = EngineClock::default();
    let mut reached_sidewalk = false;
    let mut sidewalk_walk_frames = 0u32;
    let mut road_samples = 0u32;
    for _ in 0..720 {
        let time: FrameTime = clock.advance(FrameInput::BENCHMARK);
        board.begin_crosswalk_frame(time.frame_id);
        let motion = ped.update(AgentUpdate {
            mover: &mover,
            motion_graph: None,
            query: Some(&view),
            time,
            impact: 0.0,
            player: None,
        });
        if let Some((w, r)) = motion.speeds {
            mover.set_speeds(w, r);
        }
        mover.simulate_frame(&motion.input, Some(&view), time.steps);
        let pos = mover.state.position;
        assert!(
            ped.stuck_s < 0.6,
            "pedestrian stuck on curb! stuck_s={} pos={pos:?} mode={:?}",
            ped.stuck_s,
            ped.mode
        );
        // Well inside the 640 m asphalt roadway (away from the ±5.16 m curbs): exact y = 0.0.
        if pos.x.abs() < 4.5 {
            road_samples += 1;
            assert!(
                pos.y.abs() < 1e-4,
                "vertical jitter on 640 m asphalt crosswalk: pos={pos:?}"
            );
        }
        // Well inside the 42.84 m sidewalk slab (away from the ±5.16 m curbs): exact y = SIDEWALK_Y.
        if pos.x.abs() > 5.8 {
            assert!(
                (pos.y - SIDEWALK_Y).abs() < 1e-4,
                "vertical jitter on 42.84 m sidewalk slab: pos={pos:?}"
            );
        }
        if matches!(ped.mode, PedMode::Sidewalk(_)) && pos.x > 6.0 {
            reached_sidewalk = true;
            sidewalk_walk_frames += 1;
            if sidewalk_walk_frames >= 60 {
                break;
            }
        }
    }
    assert!(
        reached_sidewalk && sidewalk_walk_frames >= 60 && road_samples > 20,
        "pedestrian failed full road crossing + opposite sidewalk walk: pos={:?} road={road_samples} sw={sidewalk_walk_frames}",
        mover.state.position
    );
    assert!(
        (mover.state.position.y - SIDEWALK_Y).abs() < 1e-4,
        "pedestrian must stand cleanly atop 0.161 m sidewalk, got y={}",
        mover.state.position.y
    );
}
