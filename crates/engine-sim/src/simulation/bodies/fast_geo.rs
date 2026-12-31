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

struct BoundPage {
    bodies: std::ops::Range<u64>,
    proxies: Vec<AssetId>,
}

#[derive(Default)]
pub(super) struct FastGeoBindings {
    world_id: u64,
    cursor: MessageCursor<FastGeoDelta>,
    live: HashMap<FastGeoPageKey, BoundPage>,
    waiting: HashSet<FastGeoPageKey>,
    dirty: Vec<FastGeoPageKey>,
    next: u64,
}

impl FastGeoBindings {
    pub(super) fn sync(
        &mut self,
        world: &World,
        ctx: &SyncCtx<'_>,
        input: &mut PhysicsInputBuffer,
        pending_cells: &mut HashSet<glam::IVec3>,
    ) {
        let dirty = &mut self.dirty;
        if world.world_id() != self.world_id || world.messages_missed(&self.cursor) {
            self.world_id = world.world_id();
            dirty.extend(self.live.keys().copied());
            dirty.extend(world.fast_geo_pages().map(|page| page.key()));
        } else if ctx
            .changed_assets
            .as_ref()
            .is_none_or(|keys| !keys.is_empty())
        {
            dirty.extend(self.live.iter().filter_map(|(&key, page)| {
                page.proxies.iter().any(|&id| ctx.reload(id)).then_some(key)
            }));
        }
        dirty.extend(
            world
                .read_messages(&mut self.cursor)
                .map(|event| event.key()),
        );
        // Both backends remove before spawning. Resolve once per key, never replay
        // intermediate mounts (including mounts entirely cancelled within this step).
        dirty.sort_unstable_by_key(|key| (key.coord.z, key.coord.x, key.coord.y, key.page_tag));
        dirty.dedup();
        for key in dirty.drain(..) {
            if let Some(old) = self.live.remove(&key) {
                input
                    .remove_bodies
                    .extend(old.bodies.map(EntityId::from_u64));
            }
            self.waiting.remove(&key);
            if let Some(page) = world.fast_geo_page(key.coord, key.page_tag)
                && !page.colliders.is_empty()
            {
                let (bound, missing) = bind_page(page, ctx.assets, input, &mut self.next);
                self.live.insert(key, bound);
                if missing {
                    self.waiting.insert(key);
                }
            }
        }
        pending_cells.extend(self.waiting.iter().map(|key| key.coord));
    }
}

fn bind_page(
    page: &FastGeoPage,
    assets: &AssetRegistry,
    input: &mut PhysicsInputBuffer,
    next: &mut u64,
) -> (BoundPage, bool) {
    // A binding owns an exclusive monotonically increasing handle range.
    // No coordinate hash, no serialized identity, no reuse across replacements.
    const BASE: u64 =
        EntityId::new(0, EntityId::SYNTHETIC_BIT | EntityId::SYNTHETIC_PHYSICS_BIT).to_u64();
    let start = BASE + *next;
    let mut proxies = Vec::new();
    let mut missing = false;
    for col in &page.colliders {
        if let FastGeoShape::ProxyAsset(id) = col.shape {
            proxies.push(id);
        }
        let Some((shape, friction, restitution)) =
            fast_geo_collider_shape(col.shape, col.scale, assets)
        else {
            missing = true;
            continue;
        };
        let entity = EntityId::from_u64(BASE + *next);
        *next += 1;
        assert!(
            *next <= u64::MAX - BASE,
            "exhausted synthetic physics handles"
        );
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity,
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
    }
    proxies.sort_unstable();
    proxies.dedup();
    proxies.shrink_to_fit();
    (
        BoundPage {
            bodies: start..BASE + *next,
            proxies,
        },
        missing,
    )
}
