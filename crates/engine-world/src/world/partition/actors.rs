//! Runtime blocks are independent of the authored cell at the same address.
//! Only inspect their rows when the spatial owner leaves the retention band.
use super::*;
use crate::streaming::StreamPlan;
use crate::world::spatial::Recovery;
use std::time::Instant;

#[derive(Default)]
pub(super) struct ActorStreaming {
    candidates: Vec<IVec3>,
    pub(super) retaining: bool,
}

impl World {
    /// An actor splitting away from a dense cell may have no spare arena block
    /// even after trying a block transfer or exchange. Only an unrequested
    /// destination can accept the saved state directly in lieu of a live row.
    pub(super) fn migrate_for_stream(
        &mut self,
        plan: &StreamPlan,
        transient: &[crate::StreamingSource],
        stats: &mut StreamingStats,
        budgeted: bool,
    ) -> Result<u32> {
        self.begin_structural_scope();
        let result = self.migrate_with_recovery(&mut |w, req| {
            let c = req.to_chunk;
            let requested = |sources| {
                plan.demand_with_sources(
                    c,
                    None,
                    ChunkResidency::Activated,
                    w.simulation_origins(),
                    sources,
                )
                .state
                    != ChunkResidency::Unloaded
            };
            if requested(w.streaming_sources())
                || (!transient.is_empty() && requested(transient))
                || !w
                    .spatial_sample(req.entity)
                    .is_some_and(|s| Self::streamable_tags(s.tags))
            {
                return Ok(Recovery::NoSpace);
            }
            if budgeted && stats.archived_this_frame as usize >= w.config.max_spawns_per_frame {
                stats.deferred_migrations = true;
                return Ok(Recovery::Defer);
            }
            let Some(row) = w.archive_actor(req.entity)? else {
                return Ok(Recovery::NoSpace);
            };
            w.persistence.dormant.push(c, row)?;
            w.despawn(req.entity);
            stats.archived_this_frame += 1;
            Ok(Recovery::Archived)
        });
        self.end_structural_scope();
        result
    }

    pub(super) fn plan_actors(
        &mut self,
        plan: &StreamPlan,
        dt: Option<f32>,
        sources: &[crate::StreamingSource],
        changes: &mut Vec<Transition>,
    ) {
        use ChunkResidency::*;
        let origins = self
            .resources
            .resource::<SimulationOrigins>()
            .map_or(&[][..], |o| o.0.as_slice());
        let actors = &mut self.partition.actors;
        actors.retaining = false;
        let arena = &self.spatial.arena;
        for (&coord, chunk) in &mut self.spatial.chunks {
            if chunk.runtime_tail(arena).is_none() {
                continue;
            }
            let mut demand = plan.demand_with_sources(coord, None, Activated, origins, sources);
            actors.retaining |= chunk
                .runtime_hold
                .apply(Activated, &mut demand, &self.config, dt);
            if demand.state == Unloaded {
                changes.push(Transition::new(None, coord, Activated, demand));
            }
        }
        // Do not install placeholder blueprints or grow the immutable cell
        // directory for every address a traveling actor ever visited.
        self.persistence.dormant.candidates(
            plan.search_windows(origins, sources),
            &mut actors.candidates,
        );
        for &coord in &actors.candidates {
            let demand = plan.demand_with_sources(coord, None, Unloaded, origins, sources);
            // Runtime pages are always live. A preload alone cannot wake one.
            if demand.state == Activated {
                changes.push(Transition::new(None, coord, Unloaded, demand));
            }
        }
    }

    pub(super) fn stream_actors(
        &mut self,
        change: Transition,
        stats: &mut StreamingStats,
        budget: Option<Instant>,
    ) -> Result<bool> {
        if change.desired == ChunkResidency::Unloaded {
            return self.archive_cell(change.coord, false, stats, budget);
        }
        let coord = change.coord;
        while self.persistence.dormant.last(coord).is_some() {
            if let Some(start) = budget {
                if stats.committed_entities as usize >= self.config.max_spawns_per_frame
                    || (stats.committed_entities > 0
                        && start.elapsed().as_secs_f32() * 1000. >= self.config.commit_budget_ms)
                {
                    return Ok(false);
                }
                let arena = &self.spatial.arena;
                if arena.free_blocks_count() == 0
                    && !self
                        .spatial
                        .chunks
                        .get(&coord)
                        .and_then(|c| c.runtime_tail(arena))
                        .is_some_and(|bid| arena.header(bid).count < arena.header(bid).capacity)
                {
                    return Ok(false);
                }
            }
            self.wake_actor(coord)?;
            stats.restored_this_frame += 1;
            stats.committed_entities += 1;
        }
        Ok(true)
    }

    pub(super) fn archive_cell(
        &mut self,
        coord: IVec3,
        moved_authored: bool,
        stats: &mut StreamingStats,
        budget: Option<Instant>,
    ) -> Result<bool> {
        let Some(chunk) = self.spatial.chunks.get(&coord) else {
            return Ok(true);
        };
        let arena = &self.spatial.arena;
        if moved_authored && !chunk.has_moved_rows {
            return Ok(true);
        }
        let mut keep = Vec::new();
        let mut rows = Vec::new();
        let mut complete = true;
        // Encode from the dense tail. The normal despawn path then reclaims
        // entire blocks, empty chunk slots, ECS pages, sparse leaves and links.
        'blocks: for &bid in chunk.blocks.iter().rev() {
            if (arena.header(bid).archetype_id != 0) != moved_authored {
                continue;
            }
            let bytes = arena.block_bytes(bid);
            for (&id, &tags) in block_soa::ids(bytes)
                .iter()
                .zip(block_soa::tags(bytes))
                .rev()
            {
                if !Self::streamable_tags(tags)
                    || moved_authored && !self.registry.locations[id.index as usize].moved()
                {
                    continue;
                }
                if let Some(start) = budget {
                    let work = stats.archived_this_frame as usize + rows.len();
                    if work >= self.config.max_spawns_per_frame
                        || (work != 0
                            && start.elapsed().as_secs_f32() * 1000.
                                >= self.config.commit_budget_ms)
                    {
                        complete = false;
                        break 'blocks;
                    }
                }
                if let Some(actor) = self.archive_actor(id)? {
                    rows.push((id, actor));
                } else {
                    if moved_authored {
                        keep.push(id);
                    }
                    stats.retained_dynamic_entities += 1;
                }
            }
        }
        // A changed source row with non-serializable ownership must leave
        // its authored page before page retirement, even without a crossing.
        for id in keep {
            let loc = *self.location(id).expect("live source");
            self.move_to_runtime(id, loc, coord, self.get_row(id).expect("source row"))?;
        }
        if !rows.is_empty() {
            self.begin_structural_scope();
            let result = rows.into_iter().try_for_each(|(id, actor)| -> Result<()> {
                self.persistence.dormant.push(coord, actor)?;
                self.despawn(id);
                stats.archived_this_frame += 1;
                Ok(())
            });
            self.end_structural_scope();
            result?;
        }
        Ok(complete)
    }
}

#[cfg(test)]
mod tests;
