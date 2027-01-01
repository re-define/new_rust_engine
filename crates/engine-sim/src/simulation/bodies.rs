//! Reconcile the desired ECS state once before sending the physics packet.
//! Scene-authored bodies and streamed asset proxies share the same exit path.

use engine_assets::{AssetCursor, AssetRegistry, PhysicsProxyAsset};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_physics::{BodyKind, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer};
use engine_world::{
    FastGeoDelta, KinematicPoseEvent, MessageCursor, PhysicsActivityEvent, PhysicsProxyComponent,
    ResidencyEvent, World,
};
use glam::{DVec3, Quat, Vec3};
use std::collections::{HashMap, HashSet};

mod activity;
mod fast_geo;
mod links;

fn is_agent_or_bone(world: &World, id: EntityId) -> bool {
    world.component::<super::AgentActivity>(id).is_some()
        || world.component::<crate::BoneCollider>(id).is_some()
}

pub(super) struct BodyRecipe {
    body: PhysicsBodySpawn,
    offset: DVec3,
    relative_rotation: Quat,
    xz_radius: f32,
    first_submission: bool,
}
impl BodyRecipe {
    pub(super) fn new(world: &World, body: PhysicsBodySpawn) -> Option<Self> {
        let row = world.spatial_sample(body.entity)?;
        let offset = body.position - row.position;
        let relative_rotation = row.rotation.inverse() * body.rotation;
        let xz_radius = body.shape.xz_bounding_radius(body.rotation)
            + Vec3::new(offset.x as f32, 0.0, offset.z as f32).length();
        Some(Self {
            body,
            offset,
            relative_rotation,
            xz_radius,
            first_submission: true,
        })
    }
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct SuspendedVelocity(Vec3, Vec3);

/// Keep the last solver result on independently streamed proxies. A camera cut
/// can retire a body before the activation pass has a chance to suspend it.
pub(crate) fn writeback_body(world: &mut World, sample: &engine_physics::DynamicBodySample) {
    let id = sample.entity;
    world.set_world_transform(id, sample.position, sample.rotation, None);
    if world.location(id).is_some_and(|loc| !loc.is_persistent())
        && world.component::<PhysicsProxyComponent>(id).is_some()
        && world.component::<BodyRecipe>(id).is_none()
    {
        let v = SuspendedVelocity(sample.linear_velocity, sample.angular_velocity);
        if let Some(current) = world.component_mut::<SuspendedVelocity>(id) {
            *current = v;
        } else {
            world.insert_component(id, v);
        }
    }
}

/// Only build an index when a solver body has to leave or change shape.
/// Sorting or scanning every previous transform for each dirty body is quadratic.
struct Motion<'a> {
    previous: &'a PhysicsOutputBuffer,
    indices: std::cell::OnceCell<HashMap<EntityId, usize>>,
}
impl Motion<'_> {
    fn get(&self, id: EntityId) -> Option<SuspendedVelocity> {
        let rows = &self.previous.bodies;
        let indices = self.indices.get_or_init(|| {
            rows.iter()
                .enumerate()
                .map(|(i, s)| (s.entity, i))
                .collect()
        });
        let &i = indices.get(&id)?;
        let s = rows[i];
        Some(SuspendedVelocity(s.linear_velocity, s.angular_velocity))
    }
}

struct SyncCtx<'a> {
    assets: &'a AssetRegistry,
    motion: Motion<'a>,
    changed_assets: Option<HashSet<AssetId>>,
}
impl SyncCtx<'_> {
    fn reload(&self, key: AssetId) -> bool {
        self.changed_assets
            .as_ref()
            .is_none_or(|set| set.contains(&key))
    }
}

#[derive(Default)]
pub struct BodyBindings {
    /// Non-agent, non-bone physics entities tracked independently by the physics module
    /// across both streamed `Activated` cells and persistent/runtime spawns.
    pub(super) tracked: Vec<EntityId>,
    tracked_set: HashSet<EntityId>,
    activity_edits: Vec<(EntityId, Option<EntityTags>, Option<bool>)>,
    activity_cursor: engine_world::DeltaCursor,
    // None means a scene-authored body recipe currently owns this entity.
    live: HashMap<EntityId, Option<AssetId>>,
    proxy_cursor: engine_world::DeltaCursor,
    replaced: HashSet<EntityId>,
    links: HashMap<EntityId, engine_physics::JointLink>,
    live_links_by_parent: HashMap<EntityId, Vec<EntityId>>,
    pending_links_by_parent: HashMap<EntityId, Vec<EntityId>>,
    link_world_id: u64,
    link_tick: u64,
    body_events: Vec<EntityId>,
    dirty: Vec<EntityId>,
    seen: HashSet<EntityId>,
    pub(super) waiting: HashSet<EntityId>,
    asset_cursor: AssetCursor,
    // Only unresolved asset dependencies can block an active cell.
    pending_cells: HashSet<glam::IVec3>,
    pose_changes: Vec<EntityId>,
    /// Independent non-destructive message cursors into `World`'s unified structural event bus.
    residency_cursor: MessageCursor<ResidencyEvent>,
    physics_activity_cursor: MessageCursor<PhysicsActivityEvent>,
    kinematic_pose_cursor: MessageCursor<KinematicPoseEvent>,
    fast_geo: fast_geo::FastGeoBindings,
}
impl BodyBindings {
    /// Handles and solver samples are local to one world, even if the new
    /// world reuses the same entity generation and proxy asset.
    fn retire_world(&mut self, world: &World, input: &mut PhysicsInputBuffer) {
        fn retire<T>(live: &mut HashMap<EntityId, T>, removed: &mut Vec<EntityId>) {
            let start = removed.len();
            removed.extend(live.drain().map(|(id, _)| id));
            removed[start..].sort_unstable_by_key(|id| id.to_u64());
        }
        retire(&mut self.links, &mut input.remove_joints);
        retire(&mut self.live, &mut input.remove_bodies);
        self.live_links_by_parent.clear();
        self.pending_links_by_parent.clear();
        self.waiting.clear();
        self.physics_activity_cursor.reset();
        self.kinematic_pose_cursor.reset();
        // Keep newly registered recipes in their original order. The proxy
        // cursor rescans all current proxies, but recipes can exist without one.
        self.dirty
            .extend(world.query::<BodyRecipe>().map(|(id, _)| id));
    }

    /// A journal gap or missed message epoch means all bound proxies need to be checked.
    fn collect_changes(
        &mut self,
        world: &mut World,
        assets: &AssetRegistry,
    ) -> Option<HashSet<AssetId>> {
        let window = self
            .proxy_cursor
            .poll(world)
            .messages(&self.physics_activity_cursor)
            .watch::<PhysicsProxyComponent>();
        self.dirty.extend(
            world
                .read_messages(&mut self.physics_activity_cursor)
                .map(|ev| ev.entity),
        );
        let start = self.dirty.len();
        if window.rebuild() && self.proxy_cursor.source() == Some(world.world_id()) {
            self.dirty.extend(self.live.keys().copied());
            self.dirty.extend(self.waiting.iter().copied());
            self.dirty.extend(self.tracked.iter().copied());
        }
        let exact = window
            .delta::<PhysicsProxyComponent>()
            .apply(|id, _| self.dirty.push(id));
        debug_assert!(exact, "removals checked before collecting the proxy delta");
        self.proxy_cursor = window.commit();
        let asset_delta = assets.poll_changes_of::<PhysicsProxyAsset>(&mut self.asset_cursor);
        let changed = asset_delta
            .as_slice()
            .map(|ids| ids.iter().copied().collect::<HashSet<_>>());
        let reload = |key: AssetId| changed.as_ref().is_none_or(|set| set.contains(&key));
        if asset_delta.has_changes() && changed.as_ref().is_none_or(|keys| !keys.is_empty()) {
            self.dirty.extend(self.waiting.iter().copied());
            self.dirty.extend(
                self.live
                    .iter()
                    .filter_map(|(&id, key)| key.is_some_and(reload).then_some(id)),
            );
        }
        self.dirty[start..].sort_unstable_by_key(|id| id.to_u64());
        changed
    }

    pub fn sync(
        &mut self,
        world: &mut World,
        assets: &AssetRegistry,
        previous: &PhysicsOutputBuffer,
        input: &mut PhysicsInputBuffer,
    ) {
        self.pending_cells.clear();
        if self
            .proxy_cursor
            .source()
            .is_some_and(|id| id != world.world_id())
        {
            self.retire_world(world, input);
        }
        let changed_assets = self.collect_changes(world, assets);
        self.replaced.clear();
        self.body_events.clear();
        let ctx = SyncCtx {
            assets,
            motion: Motion {
                previous,
                indices: Default::default(),
            },
            changed_assets,
        };
        // A cell can enter and leave before the solver gets another step.
        // Resolve only the final state and preserve the full handle generation.
        // Preserve scene registration order. Reordering collider insertion
        // changes solver contact ordering even when the entity set is identical.
        self.seen.clear();
        let mut dirty = std::mem::take(&mut self.dirty);
        for id in dirty.drain(..) {
            if !self.seen.insert(id) {
                continue;
            }
            self.sync_dirty_entity(world, &ctx, input, id);
        }
        debug_assert!(self.dirty.is_empty());
        self.dirty = dirty;
        self.sync_kinematic_poses(world, input);
        self.fast_geo
            .sync(world, &ctx, input, &mut self.pending_cells);
        self.sync_links(world, input);
        for id in &self.waiting {
            if let Some(pos) = world.world_position(*id) {
                self.pending_cells.insert(world.chunk_coord_for_pos(pos));
            }
        }
    }

    fn sync_dirty_entity(
        &mut self,
        world: &mut World,
        ctx: &SyncCtx<'_>,
        input: &mut PhysicsInputBuffer,
        id: EntityId,
    ) {
        let first = world
            .component_mut::<BodyRecipe>(id)
            .is_some_and(|recipe| std::mem::take(&mut recipe.first_submission));
        let proxy = world
            .component::<PhysicsProxyComponent>(id)
            .map(|p| p.0)
            .filter(|id| id.is_valid());
        if proxy.is_some()
            && let Some(row) = world.get_row(id)
            && !row.tags.contains(EntityTags::PHYSICS_CAPABLE)
        {
            let mut tags = row.tags | EntityTags::PHYSICS_CAPABLE;
            if world.location(id).is_some_and(|loc| {
                let a = loc.activity();
                a.physics || (a.mover && tags.contains(EntityTags::STATIC_COLLIDER))
            }) {
                tags.insert(EntityTags::PHYSICS_ACTIVE);
            }
            world.set_tags(id, tags);
        }
        let row = world
            .get_row(id)
            .filter(|row| row.tags.contains(EntityTags::PHYSICS_ACTIVE));
        let has_recipe = world.component::<BodyRecipe>(id).is_some();
        let source = if has_recipe { None } else { proxy };
        if row.is_none() || (!has_recipe && source.is_none()) {
            self.waiting.remove(&id);
            if self.live.remove(&id).is_some() {
                if row.is_none()
                    && world.is_alive(id)
                    && let Some(v) = ctx.motion.get(id)
                {
                    world.insert_component(id, v);
                }
                self.body_events.push(id);
                input.remove_bodies.push(id);
            }
            return;
        }
        let row = row.unwrap();
        if let Some(&current) = self.live.get(&id) {
            if !first && current == source && !source.is_some_and(|k| ctx.reload(k)) {
                return;
            }
            self.live.remove(&id);
            self.body_events.push(id);
            input.remove_bodies.push(id);
            self.replaced.insert(id);
        }
        let Some(body) = self.build_body_spawn(world, ctx, &row, source, first) else {
            return;
        };
        self.waiting.remove(&id);
        let is_bone = world.component::<crate::BoneCollider>(id);
        if let Some(bone) = is_bone {
            input.bone_owners.push((id, bone.owner));
        }
        if row.tags.contains(EntityTags::MOVER_ENABLED) || is_bone.is_some() {
            input.non_walkable.push(id);
        }
        self.live.insert(id, source);
        self.body_events.push(id);
        input.spawn_bodies.push(body);
    }

    fn build_body_spawn(
        &mut self,
        world: &mut World,
        ctx: &SyncCtx<'_>,
        row: &engine_world::EntityRowData,
        source: Option<AssetId>,
        first: bool,
    ) -> Option<PhysicsBodySpawn> {
        let id = row.id;
        let position = world.world_position(id).unwrap();
        let mut body = if let Some(recipe) = world.component::<BodyRecipe>(id) {
            let mut body = recipe.body.clone();
            // Use the exact initial pose on first submission.
            if !first {
                body.position = position + recipe.offset;
                body.rotation = row.transform.rot() * recipe.relative_rotation;
            }
            body
        } else {
            let Some(proxy) = ctx
                .assets
                .get(AssetHandle::<PhysicsProxyAsset>::new(source.unwrap()))
            else {
                if self.replaced.contains(&id)
                    && let Some(v) = ctx.motion.get(id)
                {
                    world.insert_component(id, v);
                }
                self.waiting.insert(id);
                return None;
            };
            let kind = if row.tags.contains(EntityTags::DYNAMIC_BODY) {
                BodyKind::Dynamic
            } else if row.tags.contains(EntityTags::KINEMATIC) {
                BodyKind::Kinematic
            } else {
                BodyKind::Static
            };
            PhysicsBodySpawn {
                entity: id,
                kind,
                position,
                rotation: row.transform.rot(),
                shape: (&proxy.shape).into(),
                mass: proxy.mass,
                friction: proxy.friction,
                restitution: proxy.restitution,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            }
        };
        // Always rebind a Mover's physics capsule with its authoritative upright orientation
        // rather than the visual transform (which includes `mesh_root_rot`). If it went
        // dormant mid-slide, also restore its crouched offset and capsule half-height.
        if let Some(mover) = world.component::<engine_mover::MoverComponent>(id) {
            body.rotation = mover.state.orientation;
            if mover.sliding() {
                body.position = mover.state.position + mover.body_offset();
                body.shape = engine_physics::PhysicsShape::capsule_y(
                    mover.current_half_height(),
                    mover.capsule_radius,
                );
            }
        }
        let suspended = world.remove_component::<SuspendedVelocity>(id);
        if !first
            && let Some(v) = suspended.or_else(|| {
                self.replaced
                    .contains(&id)
                    .then(|| ctx.motion.get(id))
                    .flatten()
            })
        {
            body.linear_velocity = v.0;
            body.angular_velocity = v.1;
        }
        Some(body)
    }

    /// Controller capsules and animated bones have dedicated target producers.
    /// All other authored colliders follow world transform edits before any character sweeps.
    fn sync_kinematic_poses(&mut self, world: &World, input: &mut PhysicsInputBuffer) {
        self.pose_changes.clear();
        let missed = world.messages_missed(&self.kinematic_pose_cursor);
        let edits = world.read_messages(&mut self.kinematic_pose_cursor);
        if missed {
            // The cursor already points past the retained edits. Reconcile
            // against final poses without respawning bodies or their joints.
            self.pose_changes.extend(self.live.keys().copied());
        } else {
            self.pose_changes.extend(edits.map(|ev| ev.entity));
        }
        self.pose_changes.sort_unstable_by_key(|id| id.to_u64());
        self.pose_changes.dedup();
        for &id in &self.pose_changes {
            if !self.live.contains_key(&id) || world.component::<crate::BoneCollider>(id).is_some()
            {
                continue;
            }
            let Some(row) = world.get_row(id) else {
                continue;
            };
            if row
                .tags
                .intersects(EntityTags::DYNAMIC_BODY | EntityTags::MOVER_ENABLED)
            {
                continue;
            }
            let mut pos = world.world_position(id).unwrap();
            let mut rot = row.transform.rot();
            if let Some(recipe) = world.component::<BodyRecipe>(id) {
                if recipe.body.kind == BodyKind::Dynamic {
                    continue;
                }
                pos += recipe.offset;
                rot *= recipe.relative_rotation;
            }
            input.pose_targets.push((id, pos, rot));
        }
    }
}
