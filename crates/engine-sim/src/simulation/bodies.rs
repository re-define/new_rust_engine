//! Reconcile the desired ECS state once before sending the physics packet.
//! Scene-authored bodies and streamed asset proxies share the same exit path.

use engine_assets::{AssetCursor, AssetRegistry, PhysicsProxyAsset};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_physics::{
    BodyKind, PhysicsActivationConfig, PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer,
};
use engine_world::{
    ChunkResidency, FastGeoDelta, KinematicPoseEvent, MessageCursor, PhysicsActivityEvent,
    PhysicsProxyComponent, ResidencyEvent, SimulationDomain, World,
};
use glam::{DVec3, Quat, Vec3};
use std::collections::{HashMap, HashSet};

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
#[cfg(test)]
struct Trigger(Vec3);
#[derive(Clone, Copy)]
struct SuspendedVelocity(Vec3, Vec3);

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
    proxy_scan_tick: u64,
    // None means a scene-authored body recipe currently owns this entity.
    live: HashMap<EntityId, Option<AssetId>>,
    tick: u64,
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
    fast_geo_cursor: MessageCursor<FastGeoDelta>,
    /// Live surrogate static collider bodies spawned directly from zero-entity `FastGeoPage`s.
    fast_geo_bodies: HashMap<engine_world::FastGeoPageKey, Vec<EntityId>>,
}
impl BodyBindings {
    fn track_candidate(&mut self, world: &World, id: EntityId) {
        if self.tracked_set.contains(&id) || is_agent_or_bone(world, id) {
            return;
        }
        let has_physics = world
            .get_row(id)
            .is_some_and(|r| r.tags.contains(EntityTags::PHYSICS_CAPABLE))
            || world.component::<BodyRecipe>(id).is_some()
            || world
                .component::<PhysicsProxyComponent>(id)
                .is_some_and(|p| p.0.is_valid());
        if has_physics && self.tracked_set.insert(id) {
            self.tracked.push(id);
        }
    }

    pub fn register(&mut self, world: &mut World, body: PhysicsBodySpawn) {
        let id = body.entity;
        let Some(row) = world.get_row(id) else { return };
        let Some(recipe) = BodyRecipe::new(world, body) else {
            return;
        };
        let fixed = recipe.body.kind == BodyKind::Static;
        world.insert_component(id, recipe);
        let mut tags = row.tags | EntityTags::PHYSICS_CAPABLE;
        if fixed {
            tags.insert(EntityTags::STATIC_COLLIDER);
        }
        if !is_agent_or_bone(world, id) {
            if self.tracked_set.insert(id) {
                self.tracked.push(id);
            }
            // Start physics-inactive until `refresh_activity` evaluates `PhysicsActivationConfig`.
            tags.remove(EntityTags::PHYSICS_ACTIVE);
            world.set_tags(id, tags);
            world.set_entity_domain_active(id, SimulationDomain::Physics, false);
        } else {
            if world.location(id).is_some_and(|l| {
                let a = l.activity();
                a.physics || (fixed && a.mover)
            }) {
                tags.insert(EntityTags::PHYSICS_ACTIVE);
            }
            world.set_tags(id, tags);
        }
        self.dirty.push(id);
    }

    /// Physics-owned activation pass: evaluates `PhysicsActivationConfig` independently over
    /// all `Activated` non-agent physics entities (both streamed cells and runtime/persistent bodies).
    /// Entities inside `Loaded` or `Unloaded` cells are guaranteed inactive.
    /// Reads `ResidencyEvent` through its own non-destructive `MessageCursor`.
    pub fn refresh_activity(
        &mut self,
        world: &mut World,
        origin: DVec3,
        cfg: &PhysicsActivationConfig,
    ) {
        // Coalesce all transitions of the same handle before changing membership.
        // A cell can leave and re-enter before the physics tick consumes the events.
        let missed = world.messages_missed(&self.residency_cursor);
        let mut cursor = self.residency_cursor;
        for ev in world.read_messages(&mut cursor) {
            if ev.activated {
                self.track_candidate(world, ev.entity);
            } else if self.tracked_set.contains(&ev.entity) {
                self.dirty.push(ev.entity);
            }
        }
        self.residency_cursor = cursor;
        if missed {
            for (id, _) in world.query_activated::<PhysicsProxyComponent>() {
                self.track_candidate(world, id);
            }
            for (id, _) in world.query_activated::<BodyRecipe>() {
                self.track_candidate(world, id);
            }
        } else {
            for (id, _) in world
                .delta::<PhysicsProxyComponent>(self.proxy_scan_tick)
                .changed()
            {
                self.track_candidate(world, id);
            }
        }
        self.proxy_scan_tick = world.change_tick();
        let extras = world.simulation_origins();
        self.tracked.retain(|&id| {
            if !world.is_entity_activated(id) || is_agent_or_bone(world, id) {
                self.tracked_set.remove(&id);
                return false;
            }
            let row = world
                .spatial_sample(id)
                .expect("activated body has a spatial row");
            let tags = row.tags;
            let was_active = row.activity.physics || tags.contains(EntityTags::PHYSICS_ACTIVE);
            let needs_tag = !tags.contains(EntityTags::PHYSICS_CAPABLE)
                && world
                    .component::<PhysicsProxyComponent>(id)
                    .is_some_and(|p| p.0.is_valid());
            let is_static = tags.contains(EntityTags::STATIC_COLLIDER)
                || !tags.intersects(EntityTags::DYNAMIC_BODY | EntityTags::KINEMATIC);
            let want_active = if is_static {
                let radius = row.radius.max(0.0);
                let extent_xz = world
                    .component::<BodyRecipe>(id)
                    .map_or(radius, |r| r.xz_radius.max(radius));
                cfg.query_active_with_radius(row.position, extent_xz, origin, extras, was_active)
            } else {
                cfg.body_active(row.position, origin, extras, was_active)
            };
            let toggle = want_active != was_active || row.activity.physics != want_active;
            if needs_tag || toggle {
                self.activity_edits.push((
                    id,
                    needs_tag.then_some(tags | EntityTags::PHYSICS_CAPABLE),
                    toggle.then_some(want_active),
                ));
            }
            true
        });
        debug_assert_eq!(self.tracked.len(), self.tracked_set.len());
        for (id, tags, physics) in self.activity_edits.drain(..) {
            if let Some(tags) = tags {
                world.set_tags(id, tags);
            }
            if let Some(active) = physics {
                world.set_entity_domain_active(id, SimulationDomain::Physics, active);
            }
        }
    }
    pub fn queue_spawn(&mut self, id: EntityId) {
        self.dirty.push(id);
    }

    #[cfg(test)]
    pub fn trigger(&mut self, world: &mut World, id: EntityId, impulse: Vec3) {
        if world.insert_component(id, Trigger(impulse)) {
            self.dirty.push(id);
        }
    }

    pub fn query_ready(&self, world: &World, feet: DVec3, support: Option<glam::IVec3>) -> bool {
        let cell = world.chunk_coord_for_pos(feet);
        self.cell_ready(world, cell)
            && support.is_none_or(|c| c == cell || self.cell_ready(world, c))
    }
    fn cell_ready(&self, world: &World, cell: glam::IVec3) -> bool {
        !self.pending_cells.contains(&cell)
            && (!world.blueprints().contains_key(&cell)
                || world.chunk_residency(cell) == ChunkResidency::Activated)
    }
    /// A journal gap or missed message epoch means all bound proxies need to be checked.
    fn collect_changes(
        &mut self,
        world: &mut World,
        assets: &AssetRegistry,
    ) -> Option<HashSet<AssetId>> {
        let missed_events = world.messages_missed(&self.physics_activity_cursor);
        self.dirty.extend(
            world
                .read_messages(&mut self.physics_activity_cursor)
                .map(|ev| ev.entity),
        );
        if missed_events {
            self.dirty.extend(self.live.keys().copied());
            self.dirty.extend(self.waiting.iter().copied());
            self.dirty.extend(self.tracked.iter().copied());
        }
        let start = self.dirty.len();
        let delta = world.delta::<PhysicsProxyComponent>(self.tick);
        if !delta.apply(|id, _| self.dirty.push(id)) {
            self.dirty.extend(delta.changed().map(|(id, _)| id));
            self.dirty.extend(
                self.live
                    .iter()
                    .filter_map(|(&id, key)| key.is_some().then_some(id)),
            );
            self.dirty.extend(self.waiting.iter().copied());
        }
        self.tick = world.change_tick();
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
        self.sync_fast_geo(world, assets, input);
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
        let recipe = world.component::<BodyRecipe>(id);
        let source = if recipe.is_some() { None } else { proxy };
        if row.is_none() || (recipe.is_none() && source.is_none()) {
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
        #[cfg(test)]
        let trigger = world.component::<Trigger>(id);
        if let Some(&current) = self.live.get(&id) {
            if !first && current == source && !source.is_some_and(|k| ctx.reload(k)) {
                #[cfg(test)]
                if let Some(t) = trigger {
                    input.trigger_zones.push((id, t.0));
                }
                return;
            }
            self.live.remove(&id);
            self.body_events.push(id);
            input.remove_bodies.push(id);
            self.replaced.insert(id);
        }
        let position = world.world_position(id).unwrap();
        let mut body = if let Some(recipe) = recipe {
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
                return;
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
        #[cfg(test)]
        if let Some(t) = trigger {
            input.trigger_zones.push((id, t.0));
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
        self.waiting.remove(&id);
        if let Some(bone) = world.component::<crate::BoneCollider>(id) {
            input.bone_owners.push((id, bone.owner));
        }
        self.live.insert(id, source);
        self.body_events.push(id);
        input.spawn_bodies.push(body);
    }

    /// Controller capsules and animated bones have dedicated target producers.
    /// All other authored colliders follow world transform edits before any character sweeps.
    fn sync_kinematic_poses(&mut self, world: &World, input: &mut PhysicsInputBuffer) {
        self.pose_changes.clear();
        self.pose_changes.extend(
            world
                .read_messages(&mut self.kinematic_pose_cursor)
                .map(|ev| ev.entity),
        );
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
