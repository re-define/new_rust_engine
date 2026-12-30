//! With no spare block, follow current runtime departures to a free row or
//! back to the source. Only the chosen path moves. Authored rows still take
//! the normal promotion path, and a stale edge cannot authorize any writes.
use super::*;
use std::collections::{HashSet, VecDeque};

#[derive(Clone, Copy)]
struct Step<'a> {
    request: &'a MigrationRequest,
    location: EntityLocation,
    parent: usize,
}

enum End {
    Cycle,
    Vacancy(BlockId),
}

pub(super) struct Routes<'a> {
    destinations: HashMap<IVec3, Vec<IVec3>>,
    departures: HashMap<(IVec3, IVec3), VecDeque<&'a MigrationRequest>>,
    visited: HashSet<IVec3>,
    search: Vec<Step<'a>>,
}

fn tail(w: &World, coord: IVec3) -> Option<(BlockId, bool)> {
    let chunk = w.spatial.chunks.get(&coord)?;
    let arena = &w.spatial.arena;
    let block = chunk.runtime_tail(arena)?;
    let header = arena.header(block);
    Some((block, header.count < header.capacity))
}

impl<'a> Routes<'a> {
    fn new(batch: &'a [MigrationRequest]) -> Self {
        let mut destinations = HashMap::<_, Vec<_>>::new();
        let mut departures = HashMap::<_, VecDeque<_>>::new();
        for req in batch {
            let rows = departures
                .entry((req.from_chunk, req.to_chunk))
                .or_default();
            if rows.is_empty() {
                destinations
                    .entry(req.from_chunk)
                    .or_default()
                    .push(req.to_chunk);
            }
            rows.push_back(req);
        }
        Self {
            destinations,
            departures,
            visited: HashSet::new(),
            search: Vec::new(),
        }
    }

    /// Build the batch index only if the normal path would need a new block.
    #[cold]
    pub fn exchange(
        routes: &mut Option<Self>,
        w: &mut World,
        batch: &'a [MigrationRequest],
        request: &'a MigrationRequest,
        location: EntityLocation,
    ) -> u32 {
        if !matches!(tail(w, request.to_chunk), Some((_, false))) {
            return 0;
        }
        let plan = routes.get_or_insert_with(|| Self::new(batch));
        let Some((index, end)) = plan.find(
            w,
            Step {
                request,
                location,
                parent: 0,
            },
        ) else {
            return 0;
        };
        plan.commit(w, index, end)
    }

    // Breadth first in request order. Consider a route once per search,
    // regardless of how many actors are moving in the same direction.
    fn find(&mut self, w: &World, first: Step<'a>) -> Option<(usize, End)> {
        self.search.clear();
        self.visited.clear();
        self.search.push(first);
        self.visited.insert(first.request.to_chunk);
        let mut next = 0;
        while next < self.search.len() {
            let parent = next;
            next += 1;
            let from = self.search[parent].request.to_chunk;
            let Some(targets) = self.destinations.get(&from) else {
                continue;
            };
            for &to in targets {
                if self.visited.contains(&to) {
                    continue;
                }
                let rows = self.departures.get_mut(&(from, to)).unwrap();
                let Some((request, location)) = current_departure(w, rows) else {
                    continue;
                };
                self.visited.insert(to);
                let index = self.search.len();
                self.search.push(Step {
                    request,
                    location,
                    parent,
                });
                if to == first.request.from_chunk {
                    return Some((index, End::Cycle));
                }
                if let Some((block, true)) = tail(w, to) {
                    return Some((index, End::Vacancy(block)));
                }
            }
        }
        None
    }

    // Write backwards so each departure leaves its original slot for the
    // predecessor. A cycle overwrites the first row before the final write.
    fn commit(&self, w: &mut World, mut index: usize, end: End) -> u32 {
        let first = self.search[0].location;
        let arena = &mut w.spatial.arena;
        let saved =
            block_soa::read_row(arena.block_bytes(first.block_id), first.row_index as usize);
        let mut target = match end {
            End::Cycle => (first.block_id, Some(first.row_index)),
            End::Vacancy(block) => (block, None),
        };
        let mut count = 0;
        loop {
            let Step {
                request,
                location,
                parent,
            } = self.search[index];
            let mut row = if index == 0 {
                saved
            } else {
                block_soa::read_row(
                    arena.block_bytes(location.block_id),
                    location.row_index as usize,
                )
            };
            debug_assert_eq!(row.id, request.entity);
            row.transform.position = request.new_local_pos.to_array();
            let bytes = arena.block_bytes_mut(target.0);
            let row_index = if let Some(slot) = target.1 {
                block_soa::replace_row(bytes, slot as usize, row);
                slot
            } else {
                block_soa::push_row(bytes, row).expect("validated runtime vacancy")
            };
            let loc = &mut w.registry.locations[request.entity.index as usize];
            loc.block_id = target.0;
            loc.row_index = row_index;
            loc.set_chunk_coord(request.to_chunk);
            count += 1;
            if index == 0 {
                break;
            }
            index = parent;
            target = (location.block_id, Some(location.row_index));
        }
        if matches!(end, End::Vacancy(_)) {
            w.remove_spatial_row(first);
        }
        count
    }
}

fn current_departure<'a>(
    w: &World,
    rows: &mut VecDeque<&'a MigrationRequest>,
) -> Option<(&'a MigrationRequest, EntityLocation)> {
    while let Some(&req) = rows.front() {
        if let Some(&loc) = w.registry.location(req.entity)
            && !loc.is_authored()
            && !loc.is_persistent()
            && loc.chunk_coord() == req.from_chunk
            && req.valid_destination()
            && w.current_crossing(req, &loc)
        {
            return Some((req, loc));
        }
        rows.pop_front();
    }
    None
}
