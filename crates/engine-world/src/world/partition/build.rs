//! Incremental assembly of an unpublished authored cell. Reserved rows have
//! no published handles, ECS columns, hierarchy, residency events, or render batches
//! until the entire cell finishes staging and atomically publishes.

use super::*;
use std::sync::Weak;

pub(super) struct Build {
    receipt: engine_jobs::io::IoReceipt,
    pub change: Transition,
    total: CellCounts,
    count: CellCounts,
    delta: Option<Weak<crate::ChunkDelta>>,
    rows: SourceRows,
    blocks: Vec<BlockId>,
    // Only the part that must reuse an existing layer's blocks needs a temporary arena.
    extra: Option<WorldMemoryArena>,
    extra_blocks: Vec<BlockId>,
    ids: Vec<(EntityId, u32, u8)>,
    components: crate::ecs::Components,
    foliage: u32,
    fast_geo: Option<std::sync::Arc<crate::FastGeoPage>>,
}

fn allocate(arena: &mut WorldMemoryArena) -> BlockId {
    arena
        .alloc_block(0, AUTHORED, BLOCK_ENTITY_CAPACITY as u16)
        .expect("checked arena capacity")
}

impl Build {
    pub fn new(
        w: &mut World,
        change: Transition,
        mut rows: CellRows,
        count: CellCounts,
        receipt: engine_jobs::io::IoReceipt,
    ) -> Result<Self> {
        let fast_geo = rows.fast_geo.take();
        let pages = count.blocks();
        let direct = pages.min(w.spatial.arena.free_blocks_count() as usize);
        let mut extra = if direct < pages {
            Some(WorldMemoryArena::new((pages - direct) as u32)?)
        } else {
            None
        };
        let extra_blocks = extra
            .iter_mut()
            .flat_map(|arena| (direct..pages).map(move |_| allocate(arena)))
            .collect();
        let blocks = (0..direct)
            .map(|_| allocate(&mut w.spatial.arena))
            .collect();
        let total = rows.counts();
        Ok(Self {
            receipt,
            change,
            total,
            count,
            delta: w.persistence.watch_delta(change.coord),
            rows: SourceRows::new(rows, w.persistence.chunk_delta(change.coord)),
            blocks,
            extra,
            extra_blocks,
            ids: Vec::with_capacity(count.total()),
            components: Default::default(),
            foliage: 0,
            fast_geo,
        })
    }

    pub(super) fn can_resume(&self, w: &World) -> bool {
        // Equal counts don't prove the same slots survived, or that the saved
        // transforms of already staged rows are still current.
        let coord = self.change.coord;
        let unchanged = match (&self.delta, w.persistence.watch_delta(coord)) {
            (None, None) => true,
            (Some(before), Some(now)) => Weak::ptr_eq(before, &now),
            _ => false,
        };
        unchanged && w.spawn_count(coord, self.total) == self.count
    }

    pub fn cancel(self, w: &mut World) {
        self.receipt
            .finish("CellDiscard", w.partition.stream_queue.frame);
        for (id, _, _) in self.ids {
            let loc = &mut w.registry.locations[id.index as usize];
            loc.table = 0;
            loc.page = 0;
            loc.table_row = 0;
            w.registry.cancel_reserved(id);
        }
        w.spatial.arena.free_blocks(&self.blocks);
    }

    pub fn step(
        &mut self,
        w: &mut World,
        stats: &mut StreamingStats,
        budget: Option<std::time::Instant>,
    ) -> bool {
        let origin = w.chunk_origin(self.change.coord);
        let cfg = w.config;
        while self.rows.remaining() > 0 {
            if let Some(start) = budget
                && (stats.committed_entities as usize >= cfg.max_spawns_per_frame
                    || (stats.committed_entities > 0
                        && self.rows.remaining().is_multiple_of(32)
                        && start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms))
            {
                return false;
            }
            let (slot, mut desc) = self.rows.next().unwrap();
            if !w.prepare_row(self.change.coord, slot, &mut desc) {
                continue;
            }
            if desc.light.is_some() {
                desc.tags.insert(EntityTags::LIGHT);
            }
            let id = w.registry.reserve();
            let (page, _) = self.count.location(self.ids.len());
            let bytes = if page < self.blocks.len() {
                w.spatial.arena.block_bytes_mut(self.blocks[page])
            } else {
                self.extra
                    .as_mut()
                    .unwrap()
                    .block_bytes_mut(self.extra_blocks[page - self.blocks.len()])
            };
            block_soa::push_row(bytes, World::make_row(id, &desc, origin)).expect("reserved row");
            self.ids.push((id, slot.1 as u32, slot.0 as u8));
            let loc = &mut w.registry.locations[id.index as usize];
            loc.set_authored(true);
            loc.set_chunk_coord(self.change.coord);
            loc.set_activity(SystemActivity::NONE);
            self.components
                .spawn_columns(&mut w.registry, id, &mut desc);
            self.foliage += u32::from(is_foliage_entity(desc.tags));
            stats.committed_entities += 1;
            stats.staged_entities += 1;
        }
        debug_assert_eq!(self.count.total(), self.ids.len());
        w.has_room(self.change.coord, self.extra_blocks.len())
    }

    pub fn publish(mut self, w: &mut World) {
        let coord = self.change.coord;
        let desired = self.change.desired;
        w.retire_blocks(coord, Retire::Authored);
        let fast_geo = self.fast_geo.take();
        let slot = {
            let (_, chunk) = w.spatial.set_residency(coord, desired);
            chunk.staged_fast_geo = fast_geo.clone();
            chunk.slot_id
        };
        if desired == ChunkResidency::Activated
            && let Some(page) = fast_geo
        {
            w.mount_fast_geo_page(page);
        }
        let arena = &mut w.spatial.arena;
        if let Some(extra) = self.extra {
            for source in self.extra_blocks {
                let dest = allocate(arena);
                arena
                    .block_payload_mut(dest)
                    .copy_from_slice(extra.block_payload(source));
                arena.header_mut(dest).count = extra.header(source).count;
                self.blocks.push(dest);
            }
        }
        for (page, &block) in self.blocks.iter().enumerate() {
            let header = arena.header_mut(block);
            header.chunk_slot = slot;
            if page >= self.count.detail.div_ceil(BLOCK_ENTITY_CAPACITY) {
                header.archetype_id = SHARED;
            }
        }
        for (i, (id, source_row, source_layer)) in self.ids.into_iter().enumerate() {
            let loc = &mut w.registry.locations[id.index as usize];
            debug_assert!(!loc.is_alive() && loc.generation == id.generation);
            loc.set_alive(true);
            loc.set_authored(true);
            loc.set_activity(SystemActivity::NONE);
            loc.set_persistent(false);
            loc.set_chunk_coord(coord);
            let (page, row) = self.count.location(i);
            loc.block_id = self.blocks[page];
            loc.row_index = row as u16;
            loc.set_source(source_row, source_layer);
        }
        w.spatial
            .chunks
            .get_mut(&coord)
            .unwrap()
            .blocks
            .extend(self.blocks);
        w.components
            .publish_columns(self.components, &mut w.registry);
        if desired == ChunkResidency::Activated {
            w.notify_residency(coord, true);
        }
        w.activity.active_foliage_count += self.foliage;
        w.activity.entity_count += self.count.total() as u32;
        self.receipt
            .finish("CellPublished", w.partition.stream_queue.frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait(
        w: &mut World,
        src: StreamSources,
        check: impl Fn(&StreamingStats) -> bool,
    ) -> Result<StreamingStats> {
        let start = Instant::now();
        loop {
            let stats = w.stream_frame(src)?;
            assert!(stats.committed_entities as usize <= w.config.max_spawns_per_frame);
            if check(&stats) {
                return Ok(stats);
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn promoted_runtime_delta_keeps_its_original_slot_across_sync_and_staged_reloads() -> Result<()>
    {
        let mut w = World::new(
            StreamingConfig {
                max_spawns_per_frame: 1,
                ..Default::default()
            },
            2,
        )?;
        let near = StreamSources::camera(DVec3::ZERO);
        w.register_chunk_blueprint(ChunkBlueprint {
            detail_entities: vec![EntitySpawnDesc::default(); 3],
            ..Default::default()
        });
        w.persistence_mut().add_runtime_entity(
            IVec3::ZERO,
            EntitySpawnDesc {
                name: "loot".into(),
                tags: EntityTags::MOVABLE,
                ..Default::default()
            },
            vec![17],
        );
        w.persistence_mut()
            .add_runtime_entity(IVec3::X, Default::default(), vec![88]);
        assert_eq!(
            wait(&mut w, near, |s| s.deferred_transitions == 0)?.total_entities,
            4
        );
        let id = w.query::<crate::NameComponent>().next().unwrap().0;
        let pos = DVec3::X * (f64::from(w.config.chunk_size_m) + 20.);
        w.set_world_transform(id, pos, Quat::IDENTITY, None);
        assert_eq!(w.migrate_dirty()?, 1);
        assert_eq!(w.persisted_custom_state(id), Some([17].as_slice()));
        assert!(w.authored_slot_key(id).is_none());
        for staged in [false, true] {
            w.unload_chunk(IVec3::ZERO);
            assert_eq!(w.name(id), Some("loot"));
            let s = if staged {
                wait(&mut w, near, |s| s.deferred_transitions == 0)?
            } else {
                w.stream_sync(near)?
            };
            assert_eq!(s.total_entities, 4);
            assert_eq!(w.query::<crate::NameComponent>().count(), 1);
            assert_eq!(w.world_position(id), Some(pos));
            assert_eq!(w.persisted_custom_state(id), Some([17].as_slice()));
        }
        Ok(())
    }

    #[test]
    fn changing_saved_slots_restarts_only_the_affected_staged_cell() -> Result<()> {
        let mut w = World::new(
            StreamingConfig {
                max_spawns_per_frame: 1,
                ..Default::default()
            },
            1,
        )?;
        let coord = IVec3::ZERO;
        let near = StreamSources::camera(DVec3::ZERO);
        let key = |index| crate::AuthoredSlotKey {
            layer: crate::AuthoredLayerKind::Detail,
            index,
        };
        w.register_chunk_blueprint(ChunkBlueprint {
            detail_entities: ["A", "B", "C"]
                .map(|name| EntitySpawnDesc {
                    name: name.into(),
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        });
        w.persistence_mut().mark_destroyed(coord, key(2));
        wait(&mut w, near, |s| s.staged_entities == 1)?;

        // A is staged. The new save also has two live rows, but now they are B and C.
        let mut save = crate::WorldPersistenceStore::default();
        save.mark_destroyed(coord, key(0));
        w.load_persistence(save);
        assert_eq!(w.stream_sync(near)?.total_entities, 2);
        let mut names: Vec<_> = w
            .query::<crate::NameComponent>()
            .map(|(_, n)| n.0.as_str())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["B", "C"]);

        // An in-place edit of an already staged row must also reach asynchronous publication.
        w.unload_chunk(coord);
        wait(&mut w, near, |s| s.staged_entities == 1)?;
        let pos = DVec3::X * 12.;
        w.persistence_mut().record_mutation(
            coord,
            key(1),
            crate::PersistedEntityState {
                world_position: pos,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                tags: None,
                custom_state: Vec::new(),
            },
        );
        let complete = wait(&mut w, near, |s| s.deferred_transitions == 0)?;
        assert_eq!(complete.total_entities, 2);
        let (id, _) = w
            .query::<crate::NameComponent>()
            .find(|(_, n)| n.0 == "B")
            .unwrap();
        assert_eq!(w.world_position(id), Some(pos));
        Ok(())
    }

    #[test]
    fn oversized_cell_is_invisible_during_staging_and_cancel_reclaims_all_rows() -> Result<()> {
        let cfg = StreamingConfig {
            max_spawns_per_frame: 3,
            ..Default::default()
        };
        let mut w = World::new(cfg, 1)?;
        let mut row = EntitySpawnDesc {
            name: "hidden".into(),
            light: Some(LightComponent::point([1.; 3], 1., 1., 0.)),
            assembly: AssetId(7),
            ..Default::default()
        };
        row.tags.insert(EntityTags::PHYSICS_CAPABLE);
        w.register_chunk_blueprint(ChunkBlueprint {
            detail_entities: vec![row; 10],
            ..Default::default()
        });
        let mut res_cursor = crate::MessageCursor::<crate::ResidencyEvent>::new();
        let mut phys_cursor = crate::MessageCursor::<crate::PhysicsActivityEvent>::new();
        let away = StreamSources::camera(DVec3::X * 2000.);
        let near = StreamSources::camera(DVec3::ZERO);
        w.stream_sync(away)?;
        let stats = wait(&mut w, near, |s| s.pending_builds > 0)?;
        assert_eq!((stats.staged_entities, stats.total_entities), (3, 0));
        assert_eq!(w.query::<LightComponent>().count(), 0);
        assert_eq!(
            w.registry.slots().iter().filter(|l| l.is_alive()).count(),
            0
        );
        assert!(w.query::<crate::AssemblyComponent>().next().is_none());
        assert!(w.peek_messages(&res_cursor).next().is_none());
        // Moving away cancels the staged build and reclaims every arena block.
        assert_eq!(w.stream_frame(away)?.pending_builds, 0);
        assert_eq!(w.arena().used_blocks_count(), 0);

        let stats = wait(&mut w, near, |s| s.deferred_transitions == 0)?;
        assert_eq!((stats.total_entities, stats.activated_chunks), (10, 1));
        assert_eq!(w.query::<LightComponent>().count(), 10);
        assert_eq!(w.query::<crate::AssemblyComponent>().count(), 10);
        // Streaming emits ResidencyEvent, NEVER mutates PHYSICS_ACTIVE directly!
        assert_eq!(
            w.read_messages(&mut res_cursor)
                .filter(|e| e.activated)
                .count(),
            10
        );
        assert!(w.read_messages(&mut phys_cursor).next().is_none());
        for (id, _) in w.query::<LightComponent>() {
            assert_eq!(w.name(id), Some("hidden"));
            assert!(w.is_entity_activated(id));
            assert!(
                !w.get_row(id)
                    .unwrap()
                    .tags
                    .contains(EntityTags::PHYSICS_ACTIVE)
            );
        }
        Ok(())
    }

    #[test]
    fn loaded_to_activated_is_zero_io_toggle_preserving_entities_and_components() -> Result<()> {
        let cfg = StreamingConfig {
            chunk_size_m: 128.0,
            loading_range_m: 256.0,
            preload_margin_m: 128.0,
            hlod_horizon_m: 768.0,
            ring_hysteresis_m: 32.0,
            max_spawns_per_frame: 1,
            ..Default::default()
        };
        let mut w = World::new(cfg, 1)?;
        let solid = EntitySpawnDesc {
            name: "bridge".into(),
            assembly: AssetId(34),
            tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE | EntityTags::STATIC_COLLIDER,
            physics_proxy: AssetId(8),
            ..Default::default()
        };
        w.register_chunk_blueprint(ChunkBlueprint {
            shared_entities: vec![solid, Default::default()],
            detail_entities: vec![EntitySpawnDesc::default(); 3],
            ..Default::default()
        });
        // Cell [0, 128]: edge at x = 128. Preload ring = [256, 384] from edge -> x = 440 (dist 312m -> Loaded).
        let preload = StreamSources::camera(DVec3::X * 440.0);
        let near = StreamSources::camera(DVec3::ZERO);
        let away = StreamSources::camera(DVec3::Z * 4000.0);

        wait(&mut w, preload, |s| s.pending_builds == 1)?;
        assert_eq!(w.stream_frame(away)?.pending_builds, 0);
        assert_eq!(w.arena().used_blocks_count(), 0);

        let mut res_cursor = crate::MessageCursor::<crate::ResidencyEvent>::new();
        let mut phys_cursor = crate::MessageCursor::<crate::PhysicsActivityEvent>::new();

        // Stage into Loaded (hidden from simulation and rendering, zero ResidencyEvent).
        let s_loaded = wait(&mut w, preload, |s| s.deferred_transitions == 0)?;
        assert_eq!((s_loaded.total_entities, s_loaded.loaded_chunks), (5, 1));
        assert_eq!(s_loaded.activated_chunks, 0);
        assert!(w.read_messages(&mut res_cursor).next().is_none());

        let id = w.query::<crate::AssemblyComponent>().next().unwrap().0;
        let block = w.location(id).unwrap().block_id;
        assert!(!w.is_entity_activated(id));
        w.insert_component(id, 7_u32);

        // Toggle Loaded -> Activated -> Loaded 3 times: zero entities committed, same EntityId & BlockId!
        for _ in 0..3 {
            let s_act = w.stream_frame(near)?;
            assert_eq!(s_act.activated_chunks, 1);
            assert_eq!(s_act.committed_entities, 0);
            assert!(w.is_entity_activated(id));
            assert_eq!(
                w.read_messages(&mut res_cursor)
                    .filter(|e| e.activated)
                    .count(),
                5
            );

            // Simulate physics module activating this entity, then cell deactivates back to Loaded.
            w.set_entity_domain_active(id, crate::SimulationDomain::Physics, true);
            assert!(
                w.get_row(id)
                    .unwrap()
                    .tags
                    .contains(EntityTags::PHYSICS_ACTIVE)
            );
            assert_eq!(w.query_active::<u32>().count(), 1);
            let _ = w.read_messages(&mut phys_cursor).count();

            let s_deact = w.stream_sync(preload)?;
            assert_eq!(s_deact.loaded_chunks, 1);
            assert_eq!(s_deact.committed_entities, 0);
            assert!(!w.is_entity_activated(id));
            assert_eq!(w.component::<u32>(id), Some(&7));
            assert_eq!(w.location(id).unwrap().block_id, block);
            assert_eq!(w.name(id), Some("bridge"));
            assert_eq!(w.query_active::<u32>().count(), 0);
            assert_eq!(
                w.read_messages(&mut phys_cursor)
                    .copied()
                    .collect::<Vec<_>>(),
                vec![crate::PhysicsActivityEvent {
                    entity: id,
                    active: false
                }]
            );
            assert_eq!(
                w.read_messages(&mut res_cursor)
                    .filter(|e| !e.activated)
                    .count(),
                5
            );
        }

        // Unload frees every block cleanly.
        assert_eq!(w.stream_sync(away)?.total_entities, 0);
        assert!(!w.is_alive(id));
        assert_eq!(w.arena().used_blocks_count(), 0);
        assert_eq!(w.query::<u32>().count(), 0);
        Ok(())
    }

    #[test]
    fn promoted_shared_actor_does_not_hide_detail_slot_with_the_same_index() -> Result<()> {
        let mut w = World::new(Default::default(), 1)?;
        let actor = EntitySpawnDesc {
            assembly: AssetId(42),
            ..Default::default()
        };
        w.register_chunk_blueprint(ChunkBlueprint {
            shared_entities: vec![actor],
            detail_entities: vec![Default::default()],
            ..Default::default()
        });
        w.update_streaming(DVec3::ZERO)?;
        let id = w.query::<crate::AssemblyComponent>().next().unwrap().0;
        w.set_tags(id, w.get_row(id).unwrap().tags | EntityTags::MOVABLE);
        w.set_world_transform(id, DVec3::X * 155., Quat::IDENTITY, None);
        assert_eq!(w.update_streaming(DVec3::Z * 4000.)?.total_entities, 1);
        for dst in [DVec3::X * 440., DVec3::ZERO, DVec3::X * 440.] {
            let s = w.update_streaming(dst)?;
            assert_eq!(s.total_entities, 2);
            assert_eq!(w.query::<crate::AssemblyComponent>().count(), 1);
            assert_eq!(w.world_position(id), Some(DVec3::X * 155.));
        }
        w.despawn(id);
        w.update_streaming(DVec3::Z * 4000.)?;
        assert_eq!(w.update_streaming(DVec3::ZERO)?.committed_entities, 2);
        Ok(())
    }

    #[test]
    fn staging_reclaims_unloaded_blocks_without_leaking_on_oom() -> Result<()> {
        let mut w = World::new(
            StreamingConfig {
                max_spawns_per_frame: 1,
                ..Default::default()
            },
            1,
        )?;
        for i in 0..15 {
            w.spawn(EntitySpawnDesc {
                world_position: DVec3::Z * 1000. * (i + 1) as f64,
                ..Default::default()
            })?;
        }
        w.register_chunk_blueprint(ChunkBlueprint {
            detail_entities: vec![
                EntitySpawnDesc {
                    world_position: DVec3::X * 9.,
                    ..Default::default()
                };
                3
            ],
            ..Default::default()
        });
        assert_eq!(w.arena().free_blocks_count(), 1);
        let near = StreamSources::camera(DVec3::ZERO);
        wait(&mut w, near, |s| s.pending_builds == 1)?;
        wait(&mut w, near, |s| s.deferred_transitions == 0)?;
        let bid = w.chunk(IVec3::ZERO).unwrap().blocks[0];
        for &id in block_soa::ids(w.arena().block_bytes(bid)) {
            assert_eq!(w.world_position(id), Some(DVec3::X * 9.));
            assert_eq!(w.location(id).unwrap().block_id, bid);
        }
        assert_eq!(w.arena().header(bid).count, 3);
        assert_eq!(w.arena().free_blocks_count(), 0);
        Ok(())
    }
}
