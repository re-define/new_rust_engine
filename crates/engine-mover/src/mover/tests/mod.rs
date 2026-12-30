use super::*;

use engine_core::time::{EngineClock, FrameInput};
use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsShape, QueryWorld};

fn cuboid_body(
    id: u32,
    position: DVec3,
    kind: BodyKind,
    half_extents: [f32; 3],
    mass: f32,
    friction: f32,
) -> PhysicsBodySpawn {
    PhysicsBodySpawn {
        entity: EntityId::new(id, 1),
        position,
        rotation: Quat::IDENTITY,
        kind,
        shape: PhysicsShape::cuboid(half_extents),
        mass,
        friction,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    }
}

fn static_cuboid(id: u32, position: DVec3, half_extents: [f32; 3]) -> PhysicsBodySpawn {
    cuboid_body(id, position, BodyKind::Static, half_extents, 0.0, 0.8)
}

fn kinematic_cuboid(id: u32, position: DVec3, half_extents: [f32; 3]) -> PhysicsBodySpawn {
    cuboid_body(id, position, BodyKind::Kinematic, half_extents, 0.0, 0.8)
}

fn dynamic_cuboid(
    id: u32,
    position: DVec3,
    half_extents: [f32; 3],
    mass: f32,
    friction: f32,
) -> PhysicsBodySpawn {
    cuboid_body(
        id,
        position,
        BodyKind::Dynamic,
        half_extents,
        mass,
        friction,
    )
}

fn world_with_bodies(bodies: impl IntoIterator<Item = PhysicsBodySpawn>) -> QueryWorld {
    let mut world = QueryWorld::default();
    let mut input = PhysicsInputBuffer::default();
    input.spawn_bodies.extend(bodies);
    world.sync_inputs(&input, 1);
    world
}

mod modifiers_trajectory;
mod platforms;
mod simulation;
mod sweep_steps;
