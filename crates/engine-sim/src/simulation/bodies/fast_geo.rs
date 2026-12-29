//! Incremental synchronization of zero-entity `FastGeoPage` static surrogate colliders.

use super::*;
use engine_world::{FastGeoPage, FastGeoPageKey, FastGeoShape};

fn fast_geo_collider_shape(
    shape: FastGeoShape,
    scale: Vec3,
    assets: &AssetRegistry,
) -> Option<(engine_physics::PhysicsShape, f32, f32)> {
    const DEFAULT_FRICTION: f32 = 0.6;
    const DEFAULT_RESTITUTION: f32 = 0.05;
    match shape {
        FastGeoShape::Box { half_extents } => {
            let s = scale.abs().max(Vec3::splat(0.01));
            Some((
                engine_physics::PhysicsShape::from(engine_assets::ColliderShape::Box {
                    half_extents: [
                        half_extents[0] * s.x,
                        half_extents[1] * s.y,
                        half_extents[2] * s.z,
                    ],
                }),
                DEFAULT_FRICTION,
                DEFAULT_RESTITUTION,
            ))
        }
        FastGeoShape::Sphere { radius } => {
            let s = scale.abs().max_element().max(0.01);
            Some((
                engine_physics::PhysicsShape::from(engine_assets::ColliderShape::Sphere {
                    radius: radius * s,
                }),
                DEFAULT_FRICTION,
                DEFAULT_RESTITUTION,
            ))
        }
        FastGeoShape::CapsuleY {
            half_height,
            radius,
        } => {
            let sy = scale.y.abs().max(0.01);
            let sr = scale.x.abs().max(scale.z.abs()).max(0.01);
            Some((
                engine_physics::PhysicsShape::capsule_y(half_height * sy, radius * sr),
                DEFAULT_FRICTION,
                DEFAULT_RESTITUTION,
            ))
        }
        FastGeoShape::ProxyAsset(asset_id) => {
            let proxy = assets.get(AssetHandle::<PhysicsProxyAsset>::new(asset_id))?;
            Some(((&proxy.shape).into(), proxy.friction, proxy.restitution))
        }
    }
}

fn mount_fast_geo_page(
    fast_geo_bodies: &mut HashMap<FastGeoPageKey, Vec<EntityId>>,
    assets: &AssetRegistry,
    input: &mut PhysicsInputBuffer,
    key: FastGeoPageKey,
    page: &FastGeoPage,
) {
    if let Some(old) = fast_geo_bodies.remove(&key) {
        input.remove_bodies.extend(old);
    }
    if page.colliders.is_empty() {
        return;
    }
    let mut spawned = Vec::with_capacity(page.colliders.len());
    for col in &page.colliders {
        let Some((shape, friction, restitution)) =
            fast_geo_collider_shape(col.shape, col.scale, assets)
        else {
            continue;
        };
        let surrogate = EntityId::new(
            col.surrogate_key as u32,
            ((col.surrogate_key >> 32) as u32) | 0x8000_0000,
        );
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: surrogate,
            kind: BodyKind::Static,
            position: col.world_position,
            rotation: col.rotation,
            shape,
            mass: 0.0,
            friction,
            restitution,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        spawned.push(surrogate);
    }
    if !spawned.is_empty() {
        fast_geo_bodies.insert(key, spawned);
    }
}

impl BodyBindings {
    pub(super) fn sync_fast_geo(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        input: &mut PhysicsInputBuffer,
    ) {
        if world.messages_missed(&self.fast_geo_cursor) {
            let _ = world.read_messages(&mut self.fast_geo_cursor).count();
            for (_, ids) in self.fast_geo_bodies.drain() {
                input.remove_bodies.extend(ids);
            }
            for page in world.fast_geo_pages() {
                mount_fast_geo_page(&mut self.fast_geo_bodies, assets, input, page.key(), page);
            }
            return;
        }
        for delta in world.read_messages(&mut self.fast_geo_cursor) {
            match delta {
                FastGeoDelta::Unmounted { key, .. } => {
                    if let Some(ids) = self.fast_geo_bodies.remove(key) {
                        input.remove_bodies.extend(ids);
                    }
                }
                FastGeoDelta::Mounted { key, page } => {
                    mount_fast_geo_page(&mut self.fast_geo_bodies, assets, input, *key, page);
                }
            }
        }
    }
}
