use crate::course::{self, LAST, LEG_METERS, ROUTE_METERS};
use engine_physics::PhysicsSceneQuery;
use engine_sim::{
    InputEvent, SceneBuilder, SceneControls, SceneQueries,
    authoring::*,
    game::{GameFlow, GameInput},
};
use engine_world::{Commands, MessageCursor, NameComponent, SystemContext};
use glam::{DVec3, IVec3, Vec2, Vec3};
use std::f32::consts::PI;

struct Platform(i32);
struct Checkpoint;
struct Touch(i32);

/// The orbit belongs to this actor. Only the scheduled input system writes
/// intent. Migration therefore requires no global registry or handle fixups.
struct Player {
    yaw: f32,
    pitch: f32,
    arm: f32,
    distance: f32,
    blocked: bool,
    lowered: f32,
}

impl Player {
    fn new(returning: bool) -> Self {
        Self {
            yaw: if returning { PI } else { 0. },
            pitch: 0.42,
            arm: 5.7,
            distance: 5.7,
            blocked: false,
            lowered: 0.,
        }
    }
    fn forward(&self) -> Vec3 {
        Vec3::new(self.yaw.sin(), 0., -self.yaw.cos())
    }
}

pub(super) struct Run {
    pub(super) actor: EntityId,
    pub(super) checkpoint: i32,
    pub(super) returning: bool,
    pub(super) finished: bool,
    pub(super) paused: bool,
    pub(super) waiting: bool,
    pub(super) falls: u32,
    pub(super) meters: f32,
    pub(super) elapsed: f64,
    jumps: u32,
    landings: u32,
    restart_count: u32,
}

impl Run {
    fn new(actor: EntityId) -> Self {
        Self {
            actor,
            checkpoint: 0,
            returning: false,
            finished: false,
            paused: false,
            waiting: true,
            falls: 0,
            meters: 0.,
            elapsed: 0.,
            jumps: 0,
            landings: 0,
            restart_count: 0,
        }
    }
    fn frozen(&self) -> bool {
        self.paused || self.finished || self.waiting
    }

    fn update_meters(&mut self, feet: DVec3) {
        let outbound = (course::center(0).z - feet.z).clamp(0., LEG_METERS);
        self.meters = if self.returning {
            2. * LEG_METERS - outbound
        } else {
            outbound
        } as f32;
    }
}

pub fn register(builder: &mut SceneBuilder<'_>, actor: EntityId) {
    builder.world().insert_component(actor, Player::new(false));
    builder.world().insert_resource(Run::new(actor));
    builder.world().insert_resource(GameFlow {
        paused: true,
        camera_cut: true,
        exit: false,
    });

    let schedule = builder.systems();
    let control = schedule.add(control);
    schedule.set_name(control, "RunControl");
    schedule.set_phase(control, Phase::PreStreaming);

    // Cooked cell rows already carry names and physical proxies. Install
    // transient gameplay components on publication, including new generations.
    let mut last = 0;
    let restore = schedule.add(move |world, _, commands| {
        for (entity, name) in world.query_added::<NameComponent>(last) {
            if let Some(n) = name.0.strip_prefix(course::DECK)
                && let Ok(i @ 0..=LAST) = n.parse::<i32>()
            {
                commands.insert(entity, Platform(i));
                if i % 2 == 0 {
                    commands.insert(entity, Checkpoint);
                }
            }
        }
        last = world.change_tick();
    });
    schedule.set_name(restore, "BindStreamedPlatforms");
    schedule.set_phase(restore, Phase::StreamingCommit);

    let input = schedule.add(intent);
    schedule.set_name(input, "MoveAndJump");
    schedule.set_phase(input, Phase::PreMovement);
    let contact = schedule.add(collision);
    schedule.set_name(contact, "PlatformContact");
    schedule.set_phase(contact, Phase::LateTransform);
    let mut cursor = MessageCursor::default();
    let score = schedule.add(move |world, _, _| advance(world, &mut cursor));
    schedule.set_name(score, "CheckpointAndGoal");
    schedule.set_phase(score, Phase::LateTransform);
    schedule.after(score, contact);
    let camera = schedule.add(camera);
    schedule.set_name(camera, "FollowCamera");
    schedule.set_phase(camera, Phase::LateTransform);
    schedule.after(camera, score);
}

fn control(world: &mut World, _: SystemContext, _: &mut Commands) {
    let input = world.resource::<GameInput>().expect("game input");
    if input.pressed("quit")
        && world
            .resource::<Run>()
            .is_some_and(|r| r.paused || r.finished)
    {
        world.resource_mut::<GameFlow>().unwrap().exit = true;
        return;
    }
    let restart = input.pressed("restart");
    let home = input.pressed("home");
    let pause = input.pressed("pause");
    let clear_input = pause || input.reset;
    let actor = world.resource::<Run>().unwrap().actor;
    if clear_input {
        world
            .component_mut::<MoverComponent>(actor)
            .unwrap()
            .clear_input();
    }
    let fell = world
        .component::<MoverComponent>(actor)
        .unwrap()
        .state
        .position
        .y
        < -4.;
    let run = world.resource_mut::<Run>().unwrap();
    if pause && !run.finished {
        run.paused = !run.paused;
    }
    if restart {
        let next = run.restart_count + 1;
        *run = Run::new(actor);
        run.restart_count = next;
    } else if (!home && !fell) || run.finished {
        return;
    } else if fell {
        run.falls += 1;
    }
    run.waiting = true;
    let feet = course::center(run.checkpoint);
    // A paused or cold destination can skip PlatformContact for many frames.
    run.update_meters(feet);
    let returning = run.returning;
    world
        .component_mut::<MoverComponent>(actor)
        .unwrap()
        .teleport(feet);
    *world.component_mut::<Player>(actor).unwrap() = Player::new(returning);
    world
        .resource_mut::<SceneControls>()
        .unwrap()
        .event(InputEvent::Reset);
    world.resource_mut::<GameFlow>().unwrap().camera_cut = true;
}

fn platform_below(world: &World, actor: EntityId, pos: DVec3) -> Option<EntityId> {
    let queries = world.resource::<SceneQueries>()?;
    let hit =
        queries
            .spatial
            .view()
            .raycast(pos + DVec3::Y * 0.4, Vec3::NEG_Y, 0.55, Some(actor))?;
    hit.hit_entity
        .filter(|&e| world.is_entity_activated(e) && world.has_component::<Platform>(e))
}

fn intent(world: &mut World, ctx: SystemContext, _: &mut Commands) {
    let run = world.resource::<Run>().unwrap();
    let actor = run.actor;
    let mut motion = Vec2::ZERO;
    let mut actions = ActionButtons::default();
    if run.waiting {
        let spawn = course::center(run.checkpoint);
        if platform_below(world, actor, spawn).is_some() {
            world.resource_mut::<Run>().unwrap().waiting = false;
        }
    } else if !run.frozen() && ctx.dt() > 0. {
        let input = world.resource::<GameInput>().unwrap();
        let drag = input.look;
        let wheel = input.wheel;
        motion = Vec2::new(
            input.value("right") - input.value("left"),
            input.value("forward") - input.value("back"),
        )
        .clamp_length_max(1.);
        for (slot, name) in crate::movement::ACTIONS {
            actions.set(slot, input.value(name) > 0., input.pressed(name));
        }
        let orbit = world.component_mut::<Player>(actor).unwrap();
        orbit.yaw = (orbit.yaw + drag.x).rem_euclid(2. * PI);
        orbit.pitch = (orbit.pitch + drag.y).clamp(-0.08, 1.10);
        orbit.arm = (orbit.arm - wheel * 0.4).clamp(2.4, 8.);
    }
    let forward = world.component::<Player>(actor).unwrap().forward();
    let controls = world.resource_mut::<SceneControls>().unwrap();
    controls.input.forward = forward;
    controls.input.movement = motion;
    controls.input.actions = actions;
}

fn collision(world: &mut World, ctx: SystemContext, _: &mut Commands) {
    let run = world.resource::<Run>().unwrap();
    let actor = run.actor;
    if run.frozen() || ctx.dt() <= 0. {
        return;
    }
    let mover = world.component::<MoverComponent>(actor).unwrap();
    let feet = mover.state.position;
    let jumped = mover.events.jump != 0;
    let landed = mover.events.landed;
    let contact = mover
        .state
        .grounded
        .then(|| {
            mover
                .state
                .support
                .or_else(|| platform_below(world, actor, feet))
        })
        .flatten();
    let run = world.resource_mut::<Run>().unwrap();
    run.elapsed += ctx.time.input.game_s();
    run.jumps += u32::from(jumped);
    run.landings += u32::from(landed);
    run.update_meters(feet);
    if let Some(id) = contact
        && let Some(&Platform(index)) = world.component::<Platform>(id)
        && world.has_component::<Checkpoint>(id)
        && world.is_entity_activated(id)
        && (feet.z - course::center(index).z).abs() < 1.3
    {
        world.send_message(Touch(index));
    }
}

fn advance(world: &mut World, cursor: &mut MessageCursor<Touch>) {
    let reached = world.read_messages(cursor).last().map(|v| v.0);
    let run = world.resource_mut::<Run>().unwrap();
    let mut turn = false;
    if let Some(index) = reached {
        if run.returning {
            run.checkpoint = run.checkpoint.min(index);
            if index == 0 {
                run.finished = true;
                run.meters = ROUTE_METERS;
            }
        } else {
            run.checkpoint = run.checkpoint.max(index);
            if index == LAST {
                run.returning = true;
                turn = true;
            }
        }
    }
    let paused = run.frozen();
    let actor = run.actor;
    if turn {
        *world.component_mut::<Player>(actor).unwrap() = Player::new(true);
    }
    let flow = world.resource_mut::<GameFlow>().unwrap();
    flow.camera_cut |= turn;
    flow.paused = paused;
}

// A high camera pivot starts inside a low lintel. Detect an opening that
// clears the reduced capsule, then keep the boom beneath the lintel until
// both the runner and camera have passed it. A solid wall still retracts it.
fn low_opening(q: &dyn PhysicsSceneQuery, actor: EntityId, feet: DVec3, delta: Vec3) -> bool {
    let blocked = |height| {
        q.sweep_sphere(feet + DVec3::Y * height, 0.15, delta, Some(actor))
            .is_some()
    };
    blocked(1.35) && !blocked(0.78)
}

fn camera(world: &mut World, ctx: SystemContext, _: &mut Commands) {
    let actor = world.resource::<Run>().unwrap().actor;
    let mover = world.component::<MoverComponent>(actor).unwrap();
    let feet = mover
        .display_pose(ctx.time.steps.alpha)
        .map_or(mover.state.position, |p| p.0);
    let orbit = world.component::<Player>(actor).unwrap();
    let q = world.resource::<SceneQueries>().unwrap().spatial.view();
    let away = -orbit.forward();
    let tucked = mover.sliding();
    let ahead = (mover.state.velocity.with_y(0.) * 0.22).clamp_length_max(3.6);
    // A horizontal cast can start embedded in the lintel. Test the
    // vertical opening from inside the current capsule as well.
    let approach = tucked
        && (q
            .sweep_sphere(feet + DVec3::Y * 0.72, 0.15, Vec3::Y * 0.65, Some(actor))
            .is_some()
            || low_opening(&q, actor, feet, ahead));
    let mut lowered =
        if approach || (orbit.lowered > 0. && low_opening(&q, actor, feet, away * orbit.arm)) {
            (orbit.lowered + ctx.dt() * 7.).min(1.)
        } else {
            (orbit.lowered - ctx.dt() * 4.).max(0.)
        };
    let cast = |low: f32| {
        let pitch = orbit.pitch + (0.012 - orbit.pitch) * low;
        let back = away * pitch.cos() + Vec3::Y * pitch.sin();
        let pivot = feet + DVec3::Y * f64::from(1.24 - 0.34 * low);
        let hit = q.sweep_sphere(pivot, 0.19, back * orbit.arm, Some(actor));
        let room = hit.map_or(orbit.arm, |h| (h.toi * orbit.arm - 0.08).max(0.12));
        (pivot, back, room)
    };
    let mut target = cast(lowered);
    if (tucked || lowered > 0.) && lowered < 1. && target.2 < 2.4 {
        let alternative = cast(1.);
        if alternative.2 > target.2 + 0.3 {
            target = alternative;
            lowered = 1.;
        }
    }
    let (pivot, back, desired) = target;
    let orbit = world.component_mut::<Player>(actor).unwrap();
    orbit.lowered = lowered;
    orbit.blocked = desired < orbit.arm;
    // Retract immediately. Ease out only in free space.
    orbit.distance = desired.min(orbit.distance + ctx.dt() * 8.);
    let eye = pivot + (back * orbit.distance).as_dvec3();
    world.resource_mut::<SceneControls>().unwrap().view = (eye, pivot);
}

pub fn inspect(world: &World) -> serde_json::Value {
    let run = world.resource::<Run>().unwrap();
    let id = run.actor;
    let orbit = world.component::<Player>(id).unwrap();
    let mover = world.component::<MoverComponent>(id).unwrap();
    let m = &mover.state;
    let moves = mover.policy::<crate::movement::Traversal>().unwrap();
    let uaf = world.component::<UafInstance>(id).unwrap();
    let animation = world
        .resource::<crate::runner::RunnerRig>()
        .unwrap()
        .inspect(
            uaf,
            world
                .component::<engine_sim::AnimationModule>(id)
                .expect("runner module"),
        );
    let active = world
        .query_activated::<Platform>()
        .map(|(_, p)| 1u32 << p.0)
        .fold(0, |a, b| a | b);
    let at = world.location(id).unwrap().chunk_coord();
    let support_id = platform_below(world, id, m.position);
    let support = support_id
        .and_then(|e| world.component::<Platform>(e))
        .map(|p| p.0);
    let under = world.chunk_coord_for_pos(m.position);
    let active_parts = world
        .component::<engine_sim::AgentParts>(id)
        .map_or(0, |parts| {
            parts
                .0
                .iter()
                .filter(|&&part| {
                    world.is_entity_activated(part)
                        && world.location(part).is_some_and(|l| l.chunk_coord() == at)
                })
                .count()
        });
    serde_json::json!({
        "player": [id.index,id.generation], "position": m.position.to_array(),
        "chunk": at.to_array(), "active": world.is_entity_activated(id), "sample": uaf.current_sample,
        "animation": animation,
        "movement": moves.inspect(m), "velocity": m.velocity.to_array(),
        "start_residency": world.chunk_residency(IVec3::ZERO) as u8,
        "local_residency": world.chunk_residency(under) as u8, "platform_mask": active, "support": support,
        "visual_mask":course::visible_decks(world),"active_parts":active_parts,
        "support_entity": support_id.map(|e| [e.index,e.generation]),
        "arm": orbit.distance, "blocked": orbit.blocked, "lowered": orbit.lowered, "yaw": orbit.yaw,
        "grounded": m.grounded, "jumps": run.jumps, "landings": run.landings,
        "falls": run.falls, "returning": run.returning, "finished": run.finished,
        "waiting": run.waiting, "paused": run.paused, "checkpoint": run.checkpoint,
        "restarts": run.restart_count, "meters": run.meters, "elapsed": run.elapsed,
    })
}
