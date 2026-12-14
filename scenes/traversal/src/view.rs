use super::*;
use engine_core::EntityId;
use engine_physics::PhysicsSceneQuery;
use engine_runtime::{SceneControls, SceneQueries, telemetry::input_keys::*};
use engine_uaf::{AnimState, UafInstance};
use engine_world::Phase;

pub(super) fn install(engine: &mut SceneBuilder, id: EntityId) {
    let initial = (DVec3::new(-3.7, 2., -3.6), DVec3::new(0., 1., 0.8));
    let mut controls = SceneControls::new(
        id,
        initial,
        [
            "WASD move · Shift sprint · X dash",
            "Space jump ×2 · C slide · Auto climb",
            "R restart · T demo · Drag to orbit",
        ],
    );
    controls.input.forward = Vec3::Z;
    engine.world().insert_resource(controls);
    let mut demo = true;
    let mut yaw = 0.0_f32;
    let mut pitch = 0.32_f32;
    let mut zoom = 4.6_f32;
    let mut height = 0.;
    let mut orbit = false;
    let track = engine.systems().add(move |world, ctx, _| {
        let input = world.resource::<SceneControls>().unwrap().input;
        let Some(mover) = world.component::<MoverComponent>(id) else {
            return;
        };
        let pos = mover
            .display_pose(ctx.time.steps.alpha)
            .map_or(mover.state.position, |(feet, _)| feet);
        let anim = world
            .component::<UafInstance>(id)
            .map_or(AnimState::Idle, |a| a.graph.state);
        if pilot::manual(input) {
            demo = false;
        }
        if input.pressed(KEY_T) || input.pressed(KEY_R) {
            demo = input.pressed(KEY_T);
            orbit = false;
            yaw = 0.;
            pitch = 0.32;
            zoom = 4.6;
        }
        if input.drag.length_squared() > 0. || input.wheel != 0. {
            orbit = true;
            yaw -= input.drag.x * 0.005;
            pitch = (pitch + input.drag.y * 0.004).clamp(0.04, 1.25);
            zoom = (zoom * 0.9_f32.powf(input.wheel)).clamp(2.1, 8.);
        }
        let dt = ctx.time.input.view_dt() as f64;
        if pos.z < 0.2 {
            height = pos.y;
        }
        let follow = (1. - (-dt * 9.).exp()).clamp(0., 1.);
        height += (pos.y - height) * follow;
        let cut = |t: f64| {
            let u = t.clamp(0., 1.);
            u * u * (3. - 2. * u)
        };
        let back = cut((-pos.x - 0.35) / 3.9);
        let underpass = cut((4.6 - (pos.z - 21.2).abs()) / 2.65) * (1. - back);
        let pivot = pos.with_y(
            height * 0.7
                + if mover.sliding() && (!demo || orbit) {
                    0.50
                } else if demo && !orbit {
                    0.93 - 0.31 * underpass
                } else {
                    0.93
                },
        );
        let (desired, target) = if demo && !orbit {
            // Track broadside past the exercises so hands, knees and the landing remain visible.
            let close = underpass;
            let side =
                (0.76 + 0.55 * (pos.z / 5.).clamp(0., 1.) + 0.12 * (pos.z * 0.7).sin()).min(1.52);
            let range = 5.1 - 0.16 * close;
            let side_view = DVec3::new(
                -range * side.sin(),
                1.18 - 1.13 * close,
                -range * side.cos(),
            );
            let follow = cut((pos.z - 35.) / 3.) * cut((52. - pos.z) / 5.);
            let garden = cut((pos.z - 76.) / 14.);
            let arm = side_view
                .lerp(DVec3::new(-0.84, 2.26, -4.3), follow)
                .lerp(DVec3::new(-2.2, 2.45, -5.25), garden)
                .lerp(DVec3::new(-0.32, 2.15, 4.55), back)
                + DVec3::new(-1.7, 1.15, 0.) * (std::f64::consts::PI * back).sin();
            (
                pivot + arm,
                pivot + DVec3::new(0., 0.08 - 0.16 * close, 0.8 - 1.78 * back),
            )
        } else {
            let forward = Quat::from_rotation_y(yaw) * Vec3::Z;
            let elevation = if mover.sliding() {
                pitch.min(0.06)
            } else {
                pitch
            };
            let arm = (Vec3::Y * elevation.sin() - forward * elevation.cos()) * zoom;
            let target = pivot + forward.as_dvec3() * 0.42;
            (target + arm.as_dvec3(), target)
        };
        let delta = (desired - pivot).as_vec3();
        let eye = world
            .resource::<SceneQueries>()
            .and_then(|queries| queries.spatial().sweep_sphere(pivot, 0.12, delta, Some(id)))
            .map_or(desired, |hit| {
                pivot + delta.as_dvec3() * f64::from((hit.toi - 0.02).clamp(0., 1.))
            });
        let view = world.resource_mut::<SceneControls>().unwrap();
        view.view = (eye, target);
        // The side-on spectator shot must not turn the first manual step sideways.
        view.input.forward = Quat::from_rotation_y(yaw) * Vec3::Z;
        view.status = match anim {
            AnimState::Mantle => "Mantle",
            AnimState::Vault => "Vault",
            AnimState::Slide => "Slide",
            AnimState::Dash => "Dash",
            AnimState::DoubleJump => "Double jump",
            AnimState::Jump => "Jump",
            AnimState::Land => "Land",
            AnimState::Fall => "Fall",
            _ if demo => "Demo",
            _ => "Follow",
        };
    });
    engine.systems().set_phase(track, Phase::LateTransform);
    engine.systems().set_name(track, "TraversalCamera");
}
