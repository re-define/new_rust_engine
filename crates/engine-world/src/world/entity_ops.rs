//! Entity lifecycle operations (`spawn`, `despawn`, `retire_entity`), transforms,
//! visibility, simulation domain activity, and tag mutation.

use super::*;

pub(super) enum SpawnOwner {
    Direct,
    Streamed(IVec3, Layer),
    Restored(IVec3),
}

impl World {
    /// Spawn an entity into its owning spatial chunk (or Persistent Layer if `PERSISTENT` / infinite light).
    pub fn spawn(&mut self, desc: EntitySpawnDesc) -> Result<EntityId> {
        let tags = desc.tags;
        let id = self.spawn_inner(desc, SpawnOwner::Direct)?;
        if Self::streamable_tags(tags) {
            self.partition.bump_structural_epoch();
        }
        self.emit_structural(crate::StructuralEvent::Spawned {
            entity: id,
            activated: true,
            tags,
        });
        Ok(id)
    }

    pub(super) fn spawn_inner(
        &mut self,
        mut desc: EntitySpawnDesc,
        owner: SpawnOwner,
    ) -> Result<EntityId> {
        if let Some(ref light) = desc.light {
            desc.tags.insert(EntityTags::LIGHT);
            if light.kind.is_infinite() {
                desc.tags.insert(EntityTags::PERSISTENT);
            }
        }

        let id = self.registry.allocate();
        let result = self.allocate_row(id, desc, owner);
        if result.is_err() {
            self.registry.retire(id);
        }
        result
    }

    pub(super) fn make_row(id: EntityId, desc: &EntitySpawnDesc, origin: DVec3) -> EntityRowData {
        let local_pos = (desc.world_position - origin).as_vec3();
        EntityRowData {
            id,
            tags: desc
                .tags
                .without(EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD),
            transform: Transform::from_trs(local_pos, desc.rotation, desc.scale),
            bounds: [0.0, 0.0, 0.0, desc.bounds_radius],
        }
    }

    fn allocate_row(
        &mut self,
        id: EntityId,
        mut desc: EntitySpawnDesc,
        owner: SpawnOwner,
    ) -> Result<EntityId> {
        let is_persistent = desc.tags.contains(EntityTags::PERSISTENT)
            || !desc.tags.contains(EntityTags::SPATIALLY_LOADED);

        let (chunk_coord, layer) = match owner {
            SpawnOwner::Direct if is_persistent => (IVec3::ZERO, None),
            SpawnOwner::Direct => (self.chunk_coord_for_pos(desc.world_position), None),
            SpawnOwner::Streamed(c, layer) => (c, Some(layer)),
            SpawnOwner::Restored(c) => (c, None),
        };
        anyhow::ensure!(
            EntityLocation::supports_chunk(chunk_coord) && desc.world_position.is_finite(),
            "invalid spawn position or chunk outside 16-bit range: {chunk_coord:?}"
        );
        let row = Self::make_row(id, &desc, self.chunk_origin(chunk_coord));
        let (bid, ridx) = if is_persistent {
            let location = Self::insert_into_chunk_blocks(
                &mut self.spatial.arena,
                &mut self.spatial.persistent,
                row,
                0,
            )?;
            self.spatial
                .persistent_positions
                .insert(id, desc.world_position);
            location
        } else {
            self.insert_spatial_row(chunk_coord, row, layer.map_or(0, Layer::owner))?
        };

        let loc = &mut self.registry.locations[id.index as usize];
        loc.set_alive(true);
        let is_authored = layer.is_some() && !is_persistent;
        loc.set_authored(is_authored);
        // Authored streamed cells start simulation-inert until Physics/UAF/Mover/AI
        // independently activate their own domains over Activated entities.
        loc.set_activity(if is_authored {
            SystemActivity::NONE
        } else {
            SystemActivity::ALL
        });
        loc.set_persistent(is_persistent);
        loc.set_chunk_coord(chunk_coord);
        loc.block_id = bid;
        loc.row_index = ridx;
        loc.set_source(0, layer.map_or(0, |l| l as u8));

        self.components
            .spawn_columns(&mut self.registry, id, &mut desc);
        if is_foliage_entity(desc.tags) {
            self.activity.active_foliage_count =
                self.activity.active_foliage_count.saturating_add(1);
        }
        self.activity.entity_count += 1;
        Ok(id)
    }

    pub fn despawn(&mut self, id: EntityId) {
        let Some(&loc) = self.registry.location(id) else {
            return;
        };
        self.begin_structural_scope();
        let was_activated = self.is_entity_activated(id);
        let tick = self.components.changes.advance();
        let mut queue = self.events.take_hook_buffer();
        self.collect_remove_hooks(id, tick, &mut queue);
        self.events.enqueue_hooks(queue);
        let tags =
            block_soa::tags(self.spatial.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        self.remove_spatial_row(loc);
        self.retire_entity(id, tags, was_activated);
        self.end_structural_scope();
    }

    /// Collect deferred actions while the spatial row and component pages are readable.
    fn collect_remove_hooks(&self, id: EntityId, tick: u64, queue: &mut crate::HookQueue) {
        let types = self
            .components
            .entity_component_types(id, &self.registry)
            .iter()
            .copied()
            .chain(self.sparse.attached_types_for(id));
        for ty in types {
            if self.meta.has_on_remove(ty) {
                self.collect_hooks(id, ty, crate::HookKind::OnRemove, tick, queue);
            }
        }
    }

    pub(super) fn retire_entity(&mut self, id: EntityId, tags: EntityTags, was_activated: bool) {
        debug_assert!(self.events.flush_depth > 0);
        if is_foliage_entity(tags) {
            self.activity.active_foliage_count =
                self.activity.active_foliage_count.saturating_sub(1);
        }
        let location = self.registry.locations[id.index as usize];
        if !location.is_authored() {
            self.identities.release(id);
        }
        if location.is_persistent() {
            self.spatial.persistent_positions.remove(&id);
        }
        if !location.is_authored()
            && !self.partition.promoted.is_empty()
            && let Some(actor) = self.component::<PromotedActor>(id)
        {
            let (source, slot) = (actor.source, actor.slot);
            if let Some(slots) = self.partition.promoted.get_mut(&source)
                && slots.get(&slot) == Some(&id)
            {
                slots.remove(&slot);
                if slots.is_empty() {
                    self.partition.promoted.remove(&source);
                }
            }
        }

        self.components.clear_entity(id, &mut self.registry);
        let changes = &mut self.components.changes;
        let mut removal_tick = None;
        self.sparse.clear_entity(id, |ty| {
            let tick = *removal_tick.get_or_insert_with(|| changes.advance());
            changes.remove(ty, id, tick);
        });
        if !self.spatial_grid.is_empty() {
            self.spatial_grid.remove(id);
        }
        self.spatial.migration_dirty.remove(id);
        self.registry.retire(id);
        self.activity.entity_count -= 1;
        self.hierarchy.remove_entity(id);
        self.emit_structural(crate::StructuralEvent::Despawned {
            entity: id,
            was_activated,
            tags,
        });
    }

    #[inline]
    pub fn world_position(&self, id: EntityId) -> Option<DVec3> {
        self.spatial_sample(id).map(|s| s.position)
    }

    #[inline]
    pub fn spatial_sample(&self, id: EntityId) -> Option<SpatialSample> {
        self.spatial_reader()(id)
    }

    /// Join the activated ECS stream with the current spatial rows. A page of
    /// promoted actors may span many cells, so cache by actual block, never by
    /// component owner. The world borrow freezes block reuse for this iterator.
    pub fn query_activated_spatial<T: crate::Component>(
        &self,
    ) -> impl Iterator<Item = (EntityId, &T, SpatialSample)> {
        let mut sample = self.spatial_reader();
        self.query_activated::<T>().map(move |(id, value)| {
            (
                id,
                value,
                sample(id).expect("activated entity has no spatial row"),
            )
        })
    }

    #[inline]
    fn spatial_reader(&self) -> impl FnMut(EntityId) -> Option<SpatialSample> + '_ {
        let mut last = None;
        move |id| {
            let loc = self.registry.location(id)?;
            let (bytes, origin) = match last {
                Some((block, bytes, origin)) if block == loc.block_id => (bytes, origin),
                _ => {
                    let bytes = self.spatial.arena.block_bytes(loc.block_id);
                    let origin = self.chunk_origin(loc.chunk_coord());
                    last = Some((loc.block_id, bytes, origin));
                    (bytes, origin)
                }
            };
            let row = loc.row_index as usize;
            let transform = block_soa::transforms(bytes)[row];
            let position = if loc.is_persistent() {
                *self.spatial.persistent_positions.get(&id)?
            } else {
                origin + transform.pos().as_dvec3()
            };
            Some(SpatialSample {
                position,
                rotation: transform.rot(),
                radius: block_soa::bounds(bytes)[row][3],
                tags: block_soa::tags(bytes)[row],
                activity: loc.activity(),
            })
        }
    }

    pub fn get_row(&self, id: EntityId) -> Option<EntityRowData> {
        let loc = self.registry.location(id)?;
        Some(block_soa::read_row(
            self.spatial.arena.block_bytes(loc.block_id),
            loc.row_index as usize,
        ))
    }

    /// Toggle a single simulation domain (`Physics`, `Animation`, `Mover`, `Ai`) independently
    /// without clobbering other domains owned by sibling modules.
    pub fn set_entity_domain_active(
        &mut self,
        id: EntityId,
        domain: crate::SimulationDomain,
        active: bool,
    ) {
        let Some(loc) = self.registry.location(id) else {
            return;
        };
        let mut activity = loc.activity();
        match domain {
            crate::SimulationDomain::Any => {
                activity = if active {
                    SystemActivity::ALL
                } else {
                    SystemActivity::NONE
                };
            }
            crate::SimulationDomain::Physics => activity.physics = active,
            crate::SimulationDomain::Animation => activity.animation = active,
            crate::SimulationDomain::Mover => activity.mover = active,
            crate::SimulationDomain::Ai => activity.ai = active,
        }
        self.set_entity_activity(id, activity);
    }

    /// Toggle `PHYSICS_ACTIVE` and `UAF_ACTIVE` flags on an entity according to active simulation range.
    pub fn set_entity_sim_active(&mut self, id: EntityId, active: bool) {
        self.set_entity_activity(
            id,
            if active {
                SystemActivity::ALL
            } else {
                SystemActivity::NONE
            },
        )
    }

    pub fn set_entity_activity(&mut self, id: EntityId, activity: SystemActivity) {
        let Some(&loc) = self.registry.location(id) else {
            return;
        };
        // Loaded authored layers retain their live handles. Do not let a
        // delayed solver response reactivate them before the next handoff.
        if activity.any() && !self.location_activated(&loc) {
            return;
        }
        let prev_activity = loc.activity();
        let prev =
            block_soa::tags(self.spatial.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        self.components
            .set_active(&mut self.registry.locations[id.index as usize], activity);
        let mut tags = prev;
        activity.apply(&mut tags);
        if tags != prev {
            // Mutate only simulation activation bits via `block_metadata_mut` so static
            // render page caches (`RenderWorld`) are NEVER invalidated by physics/UAF toggles!
            let cols = block_soa::tags_mut(self.spatial.arena.block_metadata_mut(loc.block_id));
            cols[loc.row_index as usize] = tags;
            self.emit_structural(crate::StructuralEvent::TagsChanged {
                entity: id,
                previous: prev,
                current: tags,
            });
        } else if prev_activity != activity {
            self.emit_structural(crate::StructuralEvent::ActivityChanged {
                entity: id,
                previous: prev_activity,
                current: activity,
            });
        }
    }

    pub fn set_world_transform(
        &mut self,
        id: EntityId,
        world_pos: DVec3,
        rot: Quat,
        scale: Option<Vec3>,
    ) {
        self.write_world_transform_inner(id, world_pos, rot, scale, true);
    }

    pub(super) fn write_world_transform_inner(
        &mut self,
        id: EntityId,
        world_pos: DVec3,
        rot: Quat,
        scale: Option<Vec3>,
        mark_children_dirty: bool,
    ) {
        let Some(&loc) = self.registry.location(id) else {
            return;
        };
        let tags =
            block_soa::tags(self.spatial.arena.block_bytes(loc.block_id))[loc.row_index as usize];
        let origin = if loc.is_persistent() {
            self.spatial.persistent_positions.insert(id, world_pos);
            DVec3::ZERO
        } else {
            if Self::mobile_tags(tags) {
                if loc.is_authored() {
                    self.registry.locations[id.index as usize].mark_moved();
                    self.spatial
                        .chunks
                        .get_mut(&loc.chunk_coord())
                        .expect("authored cell")
                        .has_moved_rows = true;
                }
                self.spatial.migration_dirty.insert(id);
            }
            self.chunk_origin(loc.chunk_coord())
        };
        let local = (world_pos - origin).as_vec3();
        let xfs = block_soa::transforms_mut(self.spatial.arena.block_bytes_mut(loc.block_id));
        let scl = scale.unwrap_or_else(|| xfs[loc.row_index as usize].scl());
        xfs[loc.row_index as usize] = Transform::from_trs(local, rot, scl);
        if mark_children_dirty && self.hierarchy.has_children(id) {
            self.hierarchy.mark_dirty(id);
        }
        self.emit_structural(crate::StructuralEvent::TransformChanged { entity: id, tags });
    }

    /// Toggle an entity's render visibility via `VisibilityComponent` without relocating it.
    pub fn set_visible(&mut self, id: EntityId, visible: bool) -> bool {
        if !self.is_alive(id) {
            return false;
        }
        if let Some(vis) = self.component::<VisibilityComponent>(id)
            && vis.0 == visible
        {
            return true;
        }
        if let Some(vis) = self.component_mut::<VisibilityComponent>(id) {
            vis.0 = visible;
            true
        } else {
            self.insert_component(id, VisibilityComponent(visible))
        }
    }

    /// Return whether `id` is currently marked visible by `VisibilityComponent`.
    pub fn is_visible(&self, id: EntityId) -> bool {
        self.component::<VisibilityComponent>(id)
            .is_some_and(|v| v.0)
    }

    /// Simulation and spatial bits. Render flags in scene descriptions become
    /// VisibilityComponent, ShadowComponent and ClusterGeometryComponent at spawn.
    pub fn set_tags(&mut self, id: EntityId, tags: EntityTags) {
        let mut tags =
            tags.without(EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD);
        let Some(&loc) = self.registry.location(id) else {
            return;
        };
        let activity = EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE;
        if tags.intersects(activity) && !self.location_activated(&loc) {
            tags.remove(activity);
        }
        let cols = block_soa::tags_mut(self.spatial.arena.block_bytes_mut(loc.block_id));
        let prev = cols[loc.row_index as usize];
        if is_foliage_entity(prev) != is_foliage_entity(tags) {
            if is_foliage_entity(tags) {
                self.activity.active_foliage_count =
                    self.activity.active_foliage_count.saturating_add(1);
            } else {
                self.activity.active_foliage_count =
                    self.activity.active_foliage_count.saturating_sub(1);
            }
        }
        cols[loc.row_index as usize] = tags;
        if !loc.is_persistent() && !Self::mobile_tags(prev) && Self::mobile_tags(tags) {
            self.spatial.migration_dirty.insert(id);
        }
        if prev != tags {
            if !loc.is_authored() && Self::streamable_tags(prev) != Self::streamable_tags(tags) {
                self.partition.bump_structural_epoch();
            }
            self.emit_structural(crate::StructuralEvent::TagsChanged {
                entity: id,
                previous: prev,
                current: tags,
            });
        }
    }
}
