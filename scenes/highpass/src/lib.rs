//! A mountain road with resident couriers and streamed waystations.
mod landscape;
mod mannequin;
mod random;
mod traffic;

use anyhow::Result;
use engine_assets::{AssetRegistry, ColliderShape, MaterialAsset, primitives};
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_physics::{BodyKind, JointLink, PhysicsBodySpawn};
use engine_runtime::scene::{SceneBuilder, SceneRegistry};
use engine_world::TintComponent;
use engine_world::{EntitySpawnDesc, LightComponent};
use glam::{DVec3, Quat, Vec3};
use scene_shared::SceneClock;
use std::path::Path;

pub fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("highpass", build, |eye| eye)
}

fn paint(reg: &AssetRegistry, name: &str, base_color: [f32; 4], metallic: f32) -> AssetId {
    reg.insert_named(
        name,
        MaterialAsset {
            name: name.into(),
            base_color,
            roughness: 0.55,
            metallic,
            ..Default::default()
        },
    )
    .id
}
fn body(
    entity: EntityId,
    kind: BodyKind,
    position: DVec3,
    shape: ColliderShape,
) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity,
        kind,
        position,
        shape,
        rotation: Quat::IDENTITY,
        mass: if kind == BodyKind::Dynamic { 2. } else { 0. },
        friction: 0.62,
        restitution: 0.14,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    }
}
struct Beacon(f32);
struct Cable {
    pin: DVec3,
    lamp: EntityId,
}
enum Daylight {
    Sun,
    SkyFill,
}

fn build(engine: &mut SceneBuilder, assets: &Path, count: usize) -> Result<SceneClock> {
    let reg = engine.assets();
    landscape::build(engine, assets)?;
    traffic::build(engine, assets, count)?;
    let tags = T::LIGHT | T::LIGHT_INFINITE | T::PERSISTENT;
    let sun_entity = engine.world().spawn(EntitySpawnDesc {
        tags,
        light: Some(
            LightComponent::directional([1., 0.9, 0.8], 2., 0.4, 0.).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    let sky_fill_entity = engine.world().spawn(EntitySpawnDesc {
        tags,
        rotation: LightComponent::aiming_rotation(Vec3::new(0.4, -0.85, -0.32).normalize()),
        light: Some(LightComponent::directional(
            [0.55, 0.72, 0.95],
            0.45,
            1.,
            0.8,
        )),
        ..Default::default()
    })?;
    engine.world().insert_component(sun_entity, Daylight::Sun);
    engine
        .world()
        .insert_component(sky_fill_entity, Daylight::SkyFill);
    engine.world_graph().add(
        engine_runtime::SystemSpec::new("Daylight")
            .after(&["StreamingCommit"])
            .before(&["PreSimulation"])
            .reads(&["CelestialFrame", "Daylight"])
            .writes(&["LightComponent", "SunTransform"]),
        |world, _, cmd| {
            let Some(cel) = world.resource::<scene_shared::day_night::CelestialFrame>() else {
                return;
            };
            for (id, kind) in world.query::<Daylight>() {
                let Some(mut light) = world.component::<LightComponent>(id).copied() else {
                    continue;
                };
                match kind {
                    Daylight::Sun => {
                        cmd.transform(
                            id,
                            DVec3::ZERO,
                            LightComponent::aiming_rotation(-cel.key_toward_sky),
                            None,
                        );
                        light.color = cel.key_color;
                        light.intensity = 2.15 * cel.key_intensity_scale;
                    }
                    Daylight::SkyFill => {
                        light.color = cel.sky_fill_color;
                        light.intensity = 0.44 * cel.sky_fill_intensity_scale;
                    }
                }
                cmd.insert(id, light);
            }
        },
    );
    let orb = reg
        .insert_named("signal globe", primitives::uv_sphere(24, 16))
        .id;
    let amber = reg
        .insert_named(
            "amber glass",
            MaterialAsset {
                name: "Amber".into(),
                emissive: [3., 1.2, 0.18],
                ..Default::default()
            },
        )
        .id;
    let position = DVec3::new(-5.48, 1.15, -8.);
    let id = engine.world().spawn(EntitySpawnDesc {
        name: "Rolling counterweight".into(),
        mesh: orb,
        material: paint(&reg, "Bronze", [0.7, 0.24, 0.045, 1.], 0.46),
        world_position: position,
        tags: T::PERSISTENT | T::DYNAMIC_BODY | T::MOVABLE | T::VISIBLE | T::CAST_SHADOW,
        scale: Vec3::splat(0.46),
        ..Default::default()
    })?;
    let mut ballast = body(
        id,
        BodyKind::Dynamic,
        position,
        ColliderShape::Sphere { radius: 0.23 },
    );
    ballast.linear_velocity = Vec3::X * 5.5;
    engine.register_physics_body(ballast);
    let phase = engine
        .systems()
        .add_write::<Beacon>(|_, phase, ctx, _| phase.0 += ctx.dt * 2.88);
    engine.systems().set_name(phase, "BeaconPhase");
    let bar = reg.insert_named("Bronze strut", primitives::unit_cube()).id;
    let trim = paint(&reg, "Patinated frame", [0.13, 0.082, 0.045, 1.], 0.73);
    // Body IDs and visual cable IDs are separate so the cable never feeds the solver.

    for side in [-1., 1.] {
        let position = DVec3::new(5.4 * side, 2.6, -3.);
        let pin = position + DVec3::Y * 1.6;
        for (center, scale) in [
            (
                DVec3::new(6.2 * side, 2.1, -3.),
                Vec3::new(0.24, 4.56, 0.24),
            ),
            (pin + DVec3::X * 0.36 * side, Vec3::new(1.44, 0.19, 0.25)),
        ] {
            engine.world().spawn(EntitySpawnDesc {
                world_position: center,
                scale,
                mesh: bar,
                material: trim,
                tags: T::VISIBLE | T::PERSISTENT | T::CAST_SHADOW,
                ..Default::default()
            })?;
        }
        let anchor = engine.world().spawn(EntitySpawnDesc {
            world_position: pin,
            tags: T::PERSISTENT,
            ..Default::default()
        })?;
        engine.register_physics_body(body(
            anchor,
            BodyKind::Static,
            pin,
            ColliderShape::Sphere { radius: 0.04 },
        ));
        let id = engine.world().spawn(EntitySpawnDesc {
            name: "Pendulum".into(),
            world_position: position,
            mesh: orb,
            material: amber,
            scale: Vec3::splat(0.35),
            tags: T::PERSISTENT | T::MOVABLE | T::DYNAMIC_BODY | T::VISIBLE,
            light: Some(LightComponent::point([1., 0.46, 0.12], 10., 6., 0.18)),
            ..Default::default()
        })?;
        let mut lamp = body(
            id,
            BodyKind::Dynamic,
            position,
            ColliderShape::Sphere { radius: 0.175 },
        );
        let chain = engine.world().spawn(EntitySpawnDesc {
            world_position: pin - DVec3::Y * 0.8,
            mesh: bar,
            material: trim,
            scale: Vec3::new(0.025, 1.6, 0.025),
            tags: T::PERSISTENT | T::VISIBLE | T::MOVABLE,
            ..Default::default()
        })?;
        engine
            .world()
            .insert_component(chain, Cable { pin, lamp: id });
        lamp.linear_velocity = Vec3::Z * side as f32 * 1.6;
        engine.register_physics_body(lamp);
        engine.world().insert_bundle(
            id,
            (
                JointLink {
                    parent: anchor,
                    parent_anchor: Vec3::ZERO,
                    child_anchor: Vec3::Y * 1.6,
                    angular_limit: Some(1.1),
                },
                Beacon(side as f32),
            ),
        );
    }
    engine.world_graph().add(
        engine_runtime::SystemSpec::new("PendulumCables")
            .after(&["StreamingCommit"])
            .before(&["PreSimulation"])
            .reads(&["Transforms", "Cable"])
            .writes(&["CableTransforms"]),
        |world, _, cmd| {
            for (chain, &Cable { pin, lamp }) in world.query_active::<Cable>() {
                if let Some(end) = world.world_position(lamp) {
                    let delta = (pin - end).as_vec3();
                    if delta.length_squared() > 1e-6 {
                        cmd.transform(
                            chain,
                            pin.lerp(end, 0.5),
                            Quat::from_rotation_arc(Vec3::Y, delta.normalize()),
                            Some(Vec3::new(0.025, delta.length(), 0.025)),
                        );
                    }
                }
            }
        },
    );
    let intensity = engine
        .systems()
        .add_with::<LightComponent, Beacon>(|_, light, phase, _, _| {
            light.intensity = 11. + 2. * (phase.0).sin();
        });
    engine.systems().set_name(intensity, "BeaconLight");
    let tint = engine
        .systems()
        .add_with::<TintComponent, Beacon>(|_, render, phase, _, _| {
            let t = 0.82 + 0.18 * (phase.0).sin();
            render.0 = [1., t, 0.5 * t, 1.];
        });
    engine.systems().set_name(tint, "BeaconTint");
    Ok(SceneClock {
        audit_shots: scene_shared::DEFAULT_AUDIT_SHOTS,
        hour: 15.8,
        cycle_seconds: 720.,
        // Keep the inspection tour in daylight. Interactive mode still cycles.
        video_cycle_multiplier: 24.,
        min_video_cycle_seconds: 720.,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn camera_stays_inside_the_arch_openings() -> Result<()> {
        let mut registry = SceneRegistry::default();
        register(&mut registry)?;
        let package = registry.open(env!("CARGO_MANIFEST_DIR"))?;
        // Interpolated samples can overshoot even when all key poses are clear.
        for frame in 0..=1920 {
            let (eye, target) = package.sample_camera(frame as f32 / 1920.);
            assert!(eye.distance(target) > 1.);
            let distance = (eye.z - 22. + 32.).rem_euclid(64.) - 32.;
            if distance.abs() < 2. {
                assert!(
                    eye.x.abs() < 2.5 && eye.y < 8.,
                    "camera near a pier at frame {frame}: {eye:?}"
                );
            }
        }
        Ok(())
    }
}
