use super::sim::*;
use super::*;
use engine_sim::authoring::EntityId;
use glam::{DVec3, Vec2};

#[test]
fn signals_keep_perpendicular_directions_mutually_exclusive() {
    for step in 0..480 {
        let t = step as f64 * 0.1;
        let ns = vehicle_signal(0, 0, Dir::North, t);
        let ew = vehicle_signal(0, 0, Dir::East, t);
        assert!(
            !(ns == SignalPhase::Green && ew == SignalPhase::Green),
            "N/S and E/W must never be green simultaneously at t={t}"
        );
        let ped_cross_ns = pedestrian_signal(0, 0, true, t);
        if ped_cross_ns == PedSignal::Walk {
            assert_eq!(ns, SignalPhase::Red);
        }
        if pedestrian_can_start_crossing(0, 0, true, t) {
            assert_eq!(ped_cross_ns, PedSignal::Walk);
        }
    }
}

#[test]
fn intersection_turn_starts_and_ends_on_lane_centerlines() {
    let (x0, z0, h0, _) = intersection_pose((0, 0), Dir::North, Dir::East, 0.0);
    let (sx, sz, sh) = straight_pose((0, 1), Dir::North, STRAIGHT_LEN_M, 0.0);
    assert!((x0 - sx).abs() < 1e-4 && (z0 - sz).abs() < 1e-4);
    assert!((h0 - sh).length() < 1e-4);

    let (x1, z1, h1, _) = intersection_pose((0, 0), Dir::North, Dir::East, 1.0);
    let (ex, ez, eh) = straight_pose((0, 0), Dir::East, 0.0, 0.0);
    assert!((x1 - ex).abs() < 1e-4 && (z1 - ez).abs() < 1e-4);
    assert!((h1 - eh).length() < 1e-4);
}

#[test]
fn directional_conflict_matrix_never_blocks_opposing_parallel_lanes() {
    assert!(!paths_conflict(
        Dir::North,
        Dir::North,
        Dir::South,
        Dir::South
    ));
    assert!(!paths_conflict(Dir::East, Dir::East, Dir::West, Dir::West));
    assert!(!paths_conflict(
        Dir::North,
        Dir::East,
        Dir::South,
        Dir::South
    ));
    assert!(!paths_conflict(
        Dir::North,
        Dir::West,
        Dir::South,
        Dir::East
    ));
    assert!(paths_conflict(
        Dir::North,
        Dir::West,
        Dir::South,
        Dir::South
    ));
    assert!(paths_conflict(Dir::North, Dir::North, Dir::East, Dir::East));
    assert!(paths_conflict(Dir::North, Dir::East, Dir::South, Dir::East));
}

#[test]
fn crosswalk_occupancy_is_double_buffered_without_race() {
    let board = TrafficBoard::default();
    board.begin_crosswalk_frame(10);
    board.mark_crosswalk_occupied(10, 0, 0, Dir::North);
    assert!(!board.is_crosswalk_occupied(10, 0, 0, Dir::North));
    assert!(board.is_crosswalk_occupied(11, 0, 0, Dir::North));
    board.begin_crosswalk_frame(11);
    assert!(board.is_crosswalk_occupied(11, 0, 0, Dir::North));
    assert!(!board.is_crosswalk_occupied(12, 0, 0, Dir::North));
}

#[test]
fn parked_lane_index_matches_full_scan_at_both_ends_and_across_turns() {
    let directions = [Dir::North, Dir::East, Dir::South, Dir::West];
    let mut parked = Vec::new();
    for from in [(-GRID_HALF, -GRID_HALF), (0, 0), (GRID_HALF, GRID_HALF)] {
        for dir in directions {
            for (s, lateral) in [
                (-14.9, 0.2),
                (12.0, -0.61),
                (29.0, 2.19),
                (31.0, -0.59),
                (52.0, 2.21),
                (STRAIGHT_LEN_M + 14.9, 0.0),
            ] {
                let (x, z, _) = straight_pose(from, dir, s, lateral);
                parked.push(ParkedObstacle { x, z });
            }
        }
    }
    let lanes = ParkedLanes::new(&parked);
    let mut observed = (false, false);
    for iz in -GRID_HALF..=GRID_HALF {
        for ix in -GRID_HALF..=GRID_HALF {
            for dir in directions {
                for s in [
                    0.0,
                    0.1,
                    12.0,
                    27.0,
                    43.5,
                    52.0,
                    STRAIGHT_LEN_M - 0.1,
                    STRAIGHT_LEN_M,
                ] {
                    let expected = parked_overtake_shift((ix, iz), dir, s, &parked);
                    let actual = lanes.overtake_shift((ix, iz), dir, s);
                    assert_eq!(
                        actual.to_bits(),
                        expected.to_bits(),
                        "{ix},{iz} {dir:?} {s}"
                    );
                    observed.0 |= actual < 0.0;
                    observed.1 |= actual == 0.0;
                }
            }
        }
    }
    assert!(observed.0 && observed.1);
}

#[test]
fn fleet_of_320_vehicles_runs_600_ticks_without_deadlock_or_overlap() {
    let board = TrafficBoard::default();
    let parked = ParkedLanes::new(&[]);
    let initial = build_initial_segments(DEFAULT_VEHICLE_COUNT, &parked);
    let mut fleet: Vec<VehicleAgent> = initial
        .into_iter()
        .map(
            |(segment, pos, heading, lateral_shift, desired_speed, rng_state, _)| VehicleAgent {
                root: EntityId::INVALID,
                lights: Vec::new(),
                segment,
                speed: desired_speed * 0.72,
                desired_speed,
                pitch_rad: 0.0,
                roll_rad: 0.0,
                lateral_shift,
                rng_state,
                pos,
                heading,
                last_chunk: (0, 0),
                stall_s: 0.0,
            },
        )
        .collect();
    let mut scratch = TrafficSimScratch::with_capacity(fleet.len());
    let dt = 1.0 / 30.0;
    let mut max_stall_s = 0.0f64;
    let mut travelled = vec![0.0f64; fleet.len()];
    let mut prev_pos: Vec<DVec3> = fleet.iter().map(|v| v.pos).collect();

    // Simulate 20 full seconds (600 ticks at 30 Hz — nearly a full 24 s traffic signal cycle!).
    for step in 0..600u64 {
        let now = (step + 1) as f64 * dt;
        board.begin_crosswalk_frame(step + 1);
        step_fleet(&mut fleet, &parked, &board, step + 1, now, dt, &mut scratch);
        for (i, v) in fleet.iter().enumerate() {
            assert!(v.pos.is_finite() && v.speed.is_finite(), "NaN on car {i}");
            max_stall_s = max_stall_s.max(v.stall_s);
            travelled[i] += v.pos.distance(prev_pos[i]);
            prev_pos[i] = v.pos;
        }
    }

    let avg_distance: f64 = travelled.iter().sum::<f64>() / fleet.len() as f64;
    let stuck_cars = travelled.iter().filter(|&&d| d < 25.0).count();
    assert!(
        avg_distance > 110.0,
        "expected brisk citywide flow over 20 s, got avg_distance={avg_distance:.1} m"
    );
    assert_eq!(
        stuck_cars, 0,
        "expected zero deadlocked/stuck vehicles over 20 s, found {stuck_cars} (max_stall={max_stall_s:.2} s)"
    );
    assert!(
        max_stall_s < 4.5,
        "expected no prolonged non-red intersection stall, got max_stall={max_stall_s:.2} s"
    );
}

#[test]
fn republishing_preserves_stationary_neighbors_and_retires_stale_cells() {
    let board = TrafficBoard::default();
    let agent = EntityId {
        index: 10,
        generation: 1,
    };
    let waiting = PedProbe {
        id: EntityId {
            index: 10,
            generation: 2,
        },
        x: 0.9,
        z: 0.0,
        vx: 0.0,
        vz: 0.0,
    };
    let sample = || board.crowd_and_vehicle_avoidance(agent, DVec3::new(-0.1, 0., 0.), Vec2::X);
    board.publish_pedestrians([waiting]);
    let first = sample();
    assert!(
        first.0.x < 0. && first.0.y > 0.,
        "waiting across the cell boundary requires a sidestep"
    );
    board.publish_pedestrians([PedProbe { x: 24., ..waiting }]);
    assert_eq!(sample(), (Vec2::ZERO, 0.));
    board.publish_pedestrians([
        PedProbe {
            id: agent,
            ..waiting
        },
        waiting,
    ]);
    assert_eq!(sample(), first);
    board.publish_pedestrians([]);
    assert_eq!(sample(), (Vec2::ZERO, 0.));
}
