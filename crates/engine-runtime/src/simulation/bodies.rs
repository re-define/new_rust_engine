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

pub(super) struct BodyRecipe {
    body: PhysicsBodySpawn,
    offset: DVec3,
    relative_rotation: Quat,
    xz_radius: f32,
    first_submission: bool,
}
impl BodyRecipe {
    pub(super) fn new(world: &World, body: PhysicsBodySpawn) -> Option<Self> {
        let row = world.get_row(body.entity)?;
        let offset = body.position - world.world_position(body.entity)?;
        let relative_rotation = row.transform.rot().inverse() * body.rotation;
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
        let rows = &self.previous.dynamic_transforms;
        let indices = self
            .indices
            .get_or_init(|| rows.iter().enumerate().map(|(i, t)| (t.0, i)).collect());
        let &i = indices.get(&id)?;
        Some(SuspendedVelocity(
            rows[i].3,
            self.previous
                .angular_velocities
                .get(i)
                .copied()
                .unwrap_or_default(),
        ))
    }
}

#[derive(Default)]
pub(crate) struct BodyBindings {
    /// Non-agent, non-bone physics entities tracked independently by the physics module
    /// across both streamed `Activated` cells and persistent/runtime spawns.
    tracked: Vec<EntityId>,
    tracked_set: HashSet<EntityId>,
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
        if self.tracked_set.contains(&id)
            || world.component::<super::AgentActivity>(id).is_some()
            || world.component::<crate::BoneCollider>(id).is_some()
        {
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
        let is_agent_or_bone = world.component::<super::AgentActivity>(id).is_some()
            || world.component::<crate::BoneCollider>(id).is_some();
        if !is_agent_or_bone {
            if self.tracked_set.insert(id) {
                self.tracked.push(id);
            }
            // Start physics-inactive until `refresh_activity` evaluates `PhysicsActivationConfig`.
            tags.remove(EntityTags::PHYSICS_ACTIVE);
            world.set_tags(id, tags);
            world.set_entity_domain_active(id, SimulationDomain::Physics, false);
        } else {
            if world
                .location(id)
                .is_some_and(|l| l.activity.physics || (fixed && l.activity.mover))
            {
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
        let events: Vec<ResidencyEvent> = world
            .read_messages(&mut self.residency_cursor)
            .copied()
            .collect();
        for ev in events {
            if ev.activated {
                self.track_candidate(world, ev.entity);
            } else if self.tracked_set.remove(&ev.entity) {
                self.dirty.push(ev.entity);
            }
        }
        // Discover newly attached PhysicsProxyComponents (e.g. runtime spawns or deferred commands).
        let added_proxies: Vec<EntityId> = world
            .delta::<PhysicsProxyComponent>(self.proxy_scan_tick)
            .changed()
            .map(|(id, _)| id)
            .collect();
        self.proxy_scan_tick = world.change_tick();
        for id in added_proxies {
            self.track_candidate(world, id);
        }

        let extras: Vec<DVec3> = world.simulation_origins().to_vec();
        let tracked_set = &mut self.tracked_set;
        self.tracked.retain(|&id| {
            let Some(loc_physics) = world.location(id).map(|loc| loc.activity.physics) else {
                tracked_set.remove(&id);
                return false;
            };
            if world.component::<super::AgentActivity>(id).is_some()
                || world.component::<crate::BoneCollider>(id).is_some()
            {
                tracked_set.remove(&id);
                return false;
            }
            let Some(tags) = world.get_row(id).map(|row| row.tags) else {
                tracked_set.remove(&id);
                return false;
            };
            let was_active = loc_physics || tags.contains(EntityTags::PHYSICS_ACTIVE);
            if !world.is_entity_activated(id) {
                if was_active {
                    world.set_entity_domain_active(id, SimulationDomain::Physics, false);
                }
                return true;
            }
            let Some(pos) = world.world_position(id) else {
                tracked_set.remove(&id);
                return false;
            };
            // Ensure PHYSICS_CAPABLE is present if a valid proxy asset was attached without the tag.
            if !tags.contains(EntityTags::PHYSICS_CAPABLE)
                && world
                    .component::<PhysicsProxyComponent>(id)
                    .is_some_and(|p| p.0.is_valid())
            {
                world.set_tags(id, tags | EntityTags::PHYSICS_CAPABLE);
            }
            let is_static = tags.contains(EntityTags::STATIC_COLLIDER)
                || !tags.intersects(EntityTags::DYNAMIC_BODY | EntityTags::KINEMATIC);
            let want_active = if is_static {
                let row_radius = world.get_row(id).map_or(0.0, |r| r.bounds[3].max(0.0));
                let extent_xz = world
                    .component::<BodyRecipe>(id)
                    .map_or(row_radius, |r| r.xz_radius.max(row_radius));
                cfg.query_active_with_radius(pos, extent_xz, origin, &extras, was_active)
            } else {
                cfg.body_active(pos, origin, &extras, was_active)
            };
            if want_active != was_active || loc_physics != want_active {
                world.set_entity_domain_active(id, SimulationDomain::Physics, want_active);
            }
            true
        });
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
        let changed = self.collect_changes(world, assets);
        let reload = |key: AssetId| changed.as_ref().is_none_or(|set| set.contains(&key));
        self.replaced.clear();
        self.body_events.clear();
        let motion = Motion {
            previous,
            indices: Default::default(),
        };
        // A cell can enter and leave before the solver gets another step.
        // Resolve only the final state and preserve the full handle generation.
        // Preserve scene registration order. Reordering collider insertion
        // changes solver contact ordering even when the entity set is identical.
        self.seen.clear();
        for id in self.dirty.drain(..) {
            if !self.seen.insert(id) {
                continue;
            }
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
                    loc.activity.physics
                        || (loc.activity.mover && tags.contains(EntityTags::STATIC_COLLIDER))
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
                        && let Some(v) = motion.get(id)
                    {
                        world.insert_component(id, v);
                    }
                    self.body_events.push(id);
                    input.remove_bodies.push(id);
                }
                continue;
            }
            let row = row.unwrap();
            let trigger = world.component::<Trigger>(id);
            if let Some(&current) = self.live.get(&id) {
                if !first && current == source && !source.is_some_and(reload) {
                    if let Some(t) = trigger {
                        input.trigger_zones.push((id, t.0));
                    }
                    continue;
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
                let Some(proxy) =
                    assets.get(AssetHandle::<PhysicsProxyAsset>::new(source.unwrap()))
                else {
                    if self.replaced.contains(&id)
                        && let Some(v) = motion.get(id)
                    {
                        world.insert_component(id, v);
                    }
                    self.waiting.insert(id);
                    continue;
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
            if let Some(t) = trigger {
                input.trigger_zones.push((id, t.0));
            }
            let suspended = world.remove_component::<SuspendedVelocity>(id);
            if !first
                && let Some(v) = suspended.or_else(|| {
                    self.replaced
                        .contains(&id)
                        .then(|| motion.get(id))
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
        // Controller capsules and animated bones have dedicated target producers.
        // All other authored colliders follow world transform edits before any character sweeps.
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
        self.sync_fast_geo(world, assets, input);
        self.sync_links(world, input);
        for id in &self.waiting {
            if let Some(pos) = world.world_position(*id) {
                self.pending_cells.insert(world.chunk_coord_for_pos(pos));
            }
        }
    }

    fn sync_fast_geo(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        input: &mut PhysicsInputBuffer,
    ) {
        let deltas: Vec<FastGeoDelta> = if world.messages_missed(&self.fast_geo_cursor) {
            let _ = world.read_messages(&mut self.fast_geo_cursor).count();
            for (_, ids) in self.fast_geo_bodies.drain() {
                input.remove_bodies.extend(ids);
            }
            world
                .fast_geo_pages()
                .map(|page| FastGeoDelta::Mounted {
                    key: page.key(),
                    page: std::sync::Arc::clone(page),
                })
                .collect()
        } else {
            world
                .read_messages(&mut self.fast_geo_cursor)
                .cloned()
                .collect()
        };
        if deltas.is_empty() {
            return;
        }
        for delta in deltas {
            match delta {
                FastGeoDelta::Unmounted { key, .. } => {
                    if let Some(ids) = self.fast_geo_bodies.remove(&key) {
                        input.remove_bodies.extend(ids);
                    }
                }
                FastGeoDelta::Mounted { key, page } => {
                    if let Some(old) = self.fast_geo_bodies.remove(&key) {
                        input.remove_bodies.extend(old);
                    }
                    if page.colliders.is_empty() {
                        continue;
                    }
                    let mut spawned = Vec::with_capacity(page.colliders.len());
                    for col in &page.colliders {
                        let surrogate = EntityId::new(
                            col.surrogate_key as u32,
                            ((col.surrogate_key >> 32) as u32) | 0x8000_0000,
                        );
                        let (shape, friction, restitution) = match col.shape {
                            engine_world::FastGeoShape::Box { half_extents } => (
                                engine_physics::PhysicsShape::from(
                                    engine_assets::ColliderShape::Box {
                                        half_extents: [
                                            half_extents[0] * col.scale.x.abs().max(0.01),
                                            half_extents[1] * col.scale.y.abs().max(0.01),
                                            half_extents[2] * col.scale.z.abs().max(0.01),
                                        ],
                                    },
                                ),
                                0.6,
                                0.05,
                            ),
                            engine_world::FastGeoShape::Sphere { radius } => {
                                let s = col
                                    .scale
                                    .x
                                    .abs()
                                    .max(col.scale.y.abs())
                                    .max(col.scale.z.abs())
                                    .max(0.01);
                                (
                                    engine_physics::PhysicsShape::from(
                                        engine_assets::ColliderShape::Sphere { radius: radius * s },
                                    ),
                                    0.6,
                                    0.05,
                                )
                            }
                            engine_world::FastGeoShape::CapsuleY {
                                half_height,
                                radius,
                            } => (
                                engine_physics::PhysicsShape::capsule_y(
                                    half_height * col.scale.y.abs().max(0.01),
                                    radius * col.scale.x.abs().max(col.scale.z.abs()).max(0.01),
                                ),
                                0.6,
                                0.05,
                            ),
                            engine_world::FastGeoShape::ProxyAsset(asset_id) => {
                                let Some(proxy) =
                                    assets.get(AssetHandle::<PhysicsProxyAsset>::new(asset_id))
                                else {
                                    continue;
                                };
                                ((&proxy.shape).into(), proxy.friction, proxy.restitution)
                            }
                        };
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
                        self.fast_geo_bodies.insert(key, spawned);
                    }
                }
            }
        }
    }

    fn remove_live_link(&mut self, child: EntityId, parent: EntityId) {
        if let Some(kids) = self.live_links_by_parent.get_mut(&parent) {
            if let Some(pos) = kids.iter().position(|&id| id == child) {
                kids.swap_remove(pos);
            }
            if kids.is_empty() {
                self.live_links_by_parent.remove(&parent);
            }
        }
    }

    fn record_pending_parent(&mut self, parent: EntityId, child: EntityId) {
        let list = self.pending_links_by_parent.entry(parent).or_default();
        if !list.contains(&child) {
            list.push(child);
        }
    }

    /// Incremental O(changed) joint synchronization driven by `world.delta::<JointLink>`,
    /// `JointChildren` inverse relationships, and body lifecycle transitions (`self.body_events`).
    fn sync_links(&mut self, world: &World, input: &mut PhysicsInputBuffer) {
        let link_delta = world.delta::<engine_physics::JointLink>(self.link_tick);
        let rebuild = self.link_world_id != world.world_id() || link_delta.is_overflowed();
        if !rebuild && self.body_events.is_empty() && !link_delta.has_any() {
            self.link_tick = world.change_tick();
            return;
        }

        let mut candidates = Vec::new();
        if rebuild {
            self.link_world_id = world.world_id();
            self.pending_links_by_parent.clear();
            candidates.extend(self.links.keys().copied());
            candidates.extend(world.query::<engine_physics::JointLink>().map(|(id, _)| id));
        } else {
            link_delta.apply(|id, _| candidates.push(id));
            for i in 0..self.body_events.len() {
                let entity = self.body_events[i];
                candidates.push(entity);
                if let Some(kids) = self.live_links_by_parent.get(&entity) {
                    candidates.extend_from_slice(kids);
                }
                if let Some(kids) = self.pending_links_by_parent.remove(&entity) {
                    candidates.extend(kids);
                }
                if let Some(kids) = world.component::<super::JointChildren>(entity) {
                    candidates.extend_from_slice(&kids.0);
                }
            }
        }
        self.link_tick = world.change_tick();
        if candidates.is_empty() {
            return;
        }
        candidates.sort_unstable_by_key(|id| id.to_u64());
        candidates.dedup();

        for child in candidates {
            let desired = world
                .component::<engine_physics::JointLink>(child)
                .copied()
                .filter(|link| link.parent != child);
            if let Some(&existing) = self.links.get(&child) {
                let keep = !self.replaced.contains(&child)
                    && !self.replaced.contains(&existing.parent)
                    && self.live.contains_key(&child)
                    && self.live.contains_key(&existing.parent)
                    && desired == Some(existing);
                if keep {
                    continue;
                }
                self.links.remove(&child);
                self.remove_live_link(child, existing.parent);
                input.remove_joints.push(child);
            }
            if let Some(link) = desired {
                if self.live.contains_key(&child) && self.live.contains_key(&link.parent) {
                    self.links.insert(child, link);
                    self.live_links_by_parent
                        .entry(link.parent)
                        .or_default()
                        .push(child);
                    input.joints.push((child, link));
                } else if !self.live.contains_key(&link.parent) {
                    self.record_pending_parent(link.parent, child);
                }
            }
        }
    }
}
