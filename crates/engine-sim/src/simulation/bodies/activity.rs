//! Physics-owned activation tracking, explicit body recipe registration, and query readiness.

use super::*;
use engine_physics::PhysicsActivationConfig;
use engine_world::{ChunkResidency, SimulationDomain};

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
        let scan = self
            .activity_cursor
            .poll(world)
            .messages(&self.residency_cursor);
        if self.activity_cursor.source() != Some(world.world_id()) {
            self.tracked.clear();
            self.tracked_set.clear();
            self.residency_cursor.reset();
        }
        let mut cursor = self.residency_cursor;
        for ev in world.read_messages(&mut cursor) {
            if ev.activated {
                self.track_candidate(world, ev.entity);
            } else if self.tracked_set.contains(&ev.entity) {
                self.dirty.push(ev.entity);
            }
        }
        self.residency_cursor = cursor;
        if scan.rebuild() {
            for (id, _) in world.query_activated::<PhysicsProxyComponent>() {
                self.track_candidate(world, id);
            }
            for (id, _) in world.query_activated::<BodyRecipe>() {
                self.track_candidate(world, id);
            }
        } else {
            for (id, _) in scan.delta::<PhysicsProxyComponent>().changed() {
                self.track_candidate(world, id);
            }
        }
        self.activity_cursor = scan.commit();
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
            // Direct spawns start with all ECS domains enabled, but the
            // descriptor may only carry PHYSICS_CAPABLE. Reconcile both
            // representations so the first solver binding is published.
            let toggle = row.activity.physics != want_active
                || tags.contains(EntityTags::PHYSICS_ACTIVE) != want_active;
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
}
