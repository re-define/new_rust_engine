//! Incremental assembly of an unpublished authored layer. Reserved rows have
//! no published handles, ECS columns, hierarchy, physics events or render batches.
use super::*;

pub(super) struct Build {
    receipt: engine_jobs::io::IoReceipt,
    pub change: Transition,
    pub total: CellCounts,
    pub count: CellCounts,
    rows: std::iter::Enumerate<std::vec::IntoIter<EntitySpawnDesc>>,
    blocks: Vec<BlockId>,
    // Only the part that must reuse the old layer's blocks needs a temporary arena.
    extra: Option<WorldMemoryArena>,
    extra_blocks: Vec<BlockId>,
    ids: Vec<(EntityId, u32, u8)>,
    components: crate::ecs::Components,
    physics: Vec<EntityId>,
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
        Ok(Self {
            receipt,
            change,
            total: rows.counts(),
            count,
            rows: rows.into_rows().into_iter().enumerate(),
            blocks,
            extra,
            extra_blocks,
            ids: Vec::with_capacity(count.total()),
            components: Default::default(),
            physics: vec![],
            foliage: 0,
            fast_geo,
        })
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
        start: std::time::Instant,
    ) -> bool {
        let origin = w.chunk_origin(self.change.coord);
        let cfg = w.config;
        while self.rows.len() > 0 {
            if stats.committed_entities as usize >= cfg.max_spawns_per_frame
                || (stats.committed_entities > 0
                    && self.rows.len().is_multiple_of(32)
                    && start.elapsed().as_secs_f32() * 1000. >= cfg.commit_budget_ms)
            {
                return false;
            }
            let (index, mut desc) = self.rows.next().unwrap();
            let slot = self.total.slot(self.change.desired, index);
            if !w.prepare_row(self.change.coord, self.change.activity, slot, &mut desc) {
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
            self.ids.push((id, slot.1 as u32, slot.0.kind() as u8));
            let loc = &mut w.registry.locations[id.index as usize];
            loc.authored = true;
            loc.chunk_coord = self.change.coord;
            loc.activity = self.change.activity;
            self.components
                .spawn_columns(&mut w.registry, id, &mut desc);
            if desc.tags.contains(EntityTags::PHYSICS_ACTIVE) {
                self.physics.push(id);
            }
            self.foliage += u32::from(is_foliage_entity(desc.tags));
            stats.committed_entities += 1;
            stats.staged_entities += 1;
        }
        debug_assert_eq!(self.count.total(), self.ids.len());
        w.has_room(self.change.coord, self.extra_blocks.len())
    }
    pub fn publish(mut self, w: &mut World) {
        w.replace_overlay(self.change);
        if let Some(page) = self.fast_geo.take() {
            w.fast_geo.mount(page);
        }
        let chunk = &w.spatial.chunks[&self.change.coord];
        let slot = chunk.slot_id;
        let arena = &mut w.spatial.arena;
        if let Some(extra) = self.extra {
            for source in self.extra_blocks {
                let dest = allocate(arena);
                let bytes = arena.block_bytes_mut(dest);
                bytes[64..].copy_from_slice(&extra.block_bytes(source)[64..]);
                arena.header_mut(dest).count = extra.header(source).count;
                self.blocks.push(dest);
            }
        }
        for (page, &block) in self.blocks.iter().enumerate() {
            let header = arena.header_mut(block);
            header.chunk_slot = slot;
            if page >= self.count.overlay.div_ceil(BLOCK_ENTITY_CAPACITY) {
                header.archetype_id = SHARED;
            }
        }
        for (i, (id, source_row, source_layer)) in self.ids.into_iter().enumerate() {
            let loc = &mut w.registry.locations[id.index as usize];
            debug_assert!(!loc.alive && loc.generation == id.generation);
            loc.alive = true;
            loc.authored = true;
            loc.activity = self.change.activity;
            loc.persistent = false;
            loc.chunk_coord = self.change.coord;
            let (page, row) = self.count.location(i);
            loc.block_id = self.blocks[page];
            loc.row_index = row as u16;
            loc.source_row = source_row;
            loc.source_layer = source_layer;
        }
        w.spatial
            .chunks
            .get_mut(&self.change.coord)
            .unwrap()
            .blocks
            .extend(self.blocks);
        w.components
            .publish_columns(self.components, &mut w.registry);
        w.activity.entered_active_physics.extend(self.physics);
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
    fn oversized_layer_is_invisible_and_cancel_reclaims_all_rows() -> Result<()> {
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
            proxy_entities: vec![Default::default()],
            detail_entities: vec![row; 10],
            ..Default::default()
        });
        let far = StreamSources::camera(DVec3::X * 1000.);
        let near = StreamSources::camera(DVec3::ZERO);
        w.stream_sync(far)?;
        let proxy = block_soa::ids(
            w.arena()
                .block_bytes(w.chunk(IVec3::ZERO).unwrap().blocks[0]),
        )[0];
        let stats = wait(&mut w, near, |s| s.pending_builds > 0)?;
        assert_eq!((stats.staged_entities, stats.total_entities), (3, 1));
        assert!(w.is_alive(proxy));
        assert_eq!(w.query::<LightComponent>().count(), 0);
        assert_eq!(w.registry.slots().iter().filter(|l| l.alive).count(), 1);
        assert!(w.query::<crate::AssemblyComponent>().next().is_none());
        assert_eq!(w.simulation_changes().count(), 0);
        assert_eq!(w.stream_frame(far)?.pending_builds, 0);
        assert_eq!(w.arena().used_blocks_count(), 1);
        assert!(w.is_alive(proxy));
        let stats = wait(&mut w, near, |s| s.deferred_transitions == 0)?;
        assert_eq!((stats.total_entities, stats.active_chunks), (10, 1));
        assert!(!w.is_alive(proxy));
        assert_eq!(w.query::<LightComponent>().count(), 10);
        assert_eq!(w.query::<crate::AssemblyComponent>().count(), 10);
        assert_eq!(w.take_streaming_physics_events().0.len(), 10);
        for (id, _) in w.query::<LightComponent>() {
            assert_eq!(w.name(id), Some("hidden"));
        }
        Ok(())
    }
    #[test]
    fn shared_rows_survive_staged_swaps_and_only_toggle_static_collision() -> Result<()> {
        let mut w = World::new(
            StreamingConfig {
                max_spawns_per_frame: 1,
                ..Default::default()
            },
            1,
        )?;
        let solid = EntitySpawnDesc {
            name: "bridge".into(),
            assembly: AssetId(34),
            tags: EntityTags::VISIBLE | EntityTags::PHYSICS_CAPABLE | EntityTags::STATIC_COLLIDER,
            physics_proxy: AssetId(8),
            ..Default::default()
        };
        w.register_chunk_blueprint(ChunkBlueprint {
            proxy_entities: vec![Default::default()],
            shared_entities: vec![solid, Default::default()],
            detail_entities: vec![EntitySpawnDesc::default(); 3],
            ..Default::default()
        });
        let far = StreamSources::camera(DVec3::X * 1000.);
        let near = StreamSources::camera(DVec3::ZERO);
        let away = StreamSources::camera(DVec3::Z * 4000.);
        wait(&mut w, far, |s| s.pending_builds == 1)?;
        let partial = w.stream_frame(far)?;
        assert_eq!((partial.total_entities, partial.pending_builds), (0, 1));
        assert_eq!(w.stream_frame(away)?.pending_builds, 0);
        assert_eq!(w.arena().used_blocks_count(), 0);
        assert_eq!(w.query::<crate::AssemblyComponent>().count(), 0);
        assert_eq!(
            wait(&mut w, far, |s| s.deferred_transitions == 0)?.total_entities,
            3
        );
        let id = w.query::<crate::AssemblyComponent>().next().unwrap().0;
        let block = w.location(id).unwrap().block_id;
        w.insert_component(id, 7_u32);
        assert!(
            !w.get_row(id)
                .unwrap()
                .tags
                .contains(EntityTags::PROXY_LAYER)
        );
        assert_eq!(w.query_active::<u32>().count(), 0);
        wait(&mut w, near, |s| s.pending_builds == 1)?;
        assert_eq!(w.stream_frame(far)?.pending_builds, 0);
        assert_eq!(w.take_streaming_physics_events(), (vec![], vec![]));
        for _ in 0..3 {
            assert_eq!(
                wait(&mut w, near, |s| s.deferred_transitions == 0)?.total_entities,
                5
            );
            let tags = w.get_row(id).unwrap().tags;
            assert!(!tags.contains(EntityTags::PROXY_LAYER));
            assert!(tags.contains(EntityTags::PHYSICS_ACTIVE));
            assert_eq!(w.take_streaming_physics_events(), (vec![id], vec![]));
            assert_eq!(w.query_active::<u32>().count(), 1);
            assert_eq!(w.stream_sync(far)?.committed_entities, 1);
            assert_eq!(w.component::<u32>(id), Some(&7));
            assert_eq!(w.location(id).unwrap().block_id, block);
            assert_eq!(w.name(id), Some("bridge"));
            assert_eq!(w.take_streaming_physics_events(), (vec![], vec![id]));
            assert_eq!(w.query_active::<u32>().count(), 0);
            assert_eq!(w.arena().used_blocks_count(), 2);
        }
        assert_eq!(w.stream_sync(away)?.total_entities, 0);
        assert!(!w.is_alive(id));
        assert_eq!(w.arena().used_blocks_count(), 0);
        assert_eq!(w.query::<u32>().count(), 0);
        Ok(())
    }

    #[test]
    fn promoted_shared_actor_does_not_hide_overlay_slot_with_the_same_index() -> Result<()> {
        let mut w = World::new(Default::default(), 1)?;
        let actor = EntitySpawnDesc {
            assembly: AssetId(42),
            ..Default::default()
        };
        w.register_chunk_blueprint(ChunkBlueprint {
            shared_entities: vec![actor],
            proxy_entities: vec![Default::default()],
            detail_entities: vec![Default::default()],
            ..Default::default()
        });
        w.update_streaming(DVec3::ZERO)?;
        let id = w.query::<crate::AssemblyComponent>().next().unwrap().0;
        w.set_tags(id, w.get_row(id).unwrap().tags | EntityTags::MOVABLE);
        w.set_world_transform(id, DVec3::X * 155., Quat::IDENTITY, None);
        assert_eq!(w.update_streaming(DVec3::Z * 4000.)?.total_entities, 1);
        for dst in [DVec3::X * 1000., DVec3::ZERO, DVec3::X * 1000.] {
            let s = w.update_streaming(dst)?;
            assert_eq!((s.committed_entities, s.total_entities), (1, 2));
            assert_eq!(w.query::<crate::AssemblyComponent>().count(), 1);
            assert_eq!(w.world_position(id), Some(DVec3::X * 155.));
        }
        w.despawn(id);
        w.update_streaming(DVec3::Z * 4000.)?;
        assert_eq!(w.update_streaming(DVec3::ZERO)?.committed_entities, 2);
        Ok(())
    }

    #[test]
    fn staging_can_reclaim_the_only_available_proxy_block() -> Result<()> {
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
            proxy_entities: vec![Default::default()],
            detail_entities: vec![
                EntitySpawnDesc {
                    world_position: DVec3::X * 9.,
                    ..Default::default()
                };
                3
            ],
            ..Default::default()
        });
        w.update_streaming(DVec3::X * 1000.)?;
        assert_eq!(w.arena().free_blocks_count(), 0);
        let near = StreamSources::camera(DVec3::ZERO);
        wait(&mut w, near, |s| s.pending_builds == 1)?;
        assert_eq!(
            w.chunk(IVec3::ZERO).unwrap().residency,
            ChunkResidency::ProxyOnly
        );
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
