//! A pair of full runtime cells can exchange actors even when the arena
//! cannot lend a temporary block. Never mix this operation with a promotion.
use super::*;

type DirectedPair = (IVec3, IVec3);

#[derive(Default)]
pub(super) struct ReturnTrips<'a> {
    by_route: Option<HashMap<DirectedPair, Vec<&'a MigrationRequest>>>,
}

impl<'a> ReturnTrips<'a> {
    fn candidates(
        &mut self,
        batch: &'a [MigrationRequest],
        route: DirectedPair,
    ) -> Option<&mut Vec<&'a MigrationRequest>> {
        self.by_route
            .get_or_insert_with(|| {
                let mut routes = HashMap::<_, Vec<_>>::new();
                // Pop in the same order as the original request list.
                for req in batch.iter().rev() {
                    routes
                        .entry((req.from_chunk, req.to_chunk))
                        .or_default()
                        .push(req);
                }
                routes
            })
            .get_mut(&route)
    }

    /// Only used under arena pressure. All validation precedes either write.
    #[cold]
    pub fn exchange(
        &mut self,
        w: &mut World,
        batch: &'a [MigrationRequest],
        request: &MigrationRequest,
        src: EntityLocation,
    ) -> bool {
        let Some(target) = w.spatial.chunks.get(&request.to_chunk) else {
            return false;
        };
        let arena = &w.spatial.arena;
        let last = target
            .blocks
            .iter()
            .rev()
            .map(|&bid| arena.header(bid))
            .find(|header| header.archetype_id == 0);
        if last.is_none_or(|header| header.count < header.capacity) {
            return false;
        }
        let Some(reverse) = self.candidates(batch, (request.to_chunk, request.from_chunk)) else {
            return false;
        };
        while let Some(other) = reverse.pop() {
            let Some(&dst) = w.registry.location(other.entity) else {
                continue;
            };
            if dst.is_authored()
                || dst.is_persistent()
                || dst.chunk_coord() != other.from_chunk
                || !w.current_crossing(other, &dst)
                || !other.new_local_pos.is_finite()
            {
                continue;
            }
            let read = |loc: EntityLocation| {
                block_soa::read_row(arena.block_bytes(loc.block_id), loc.row_index as usize)
            };
            let (left, right) = (read(src), read(dst));
            debug_assert_eq!((left.id, right.id), (request.entity, other.entity));
            for (r, mut row, to) in [(request, left, dst), (other, right, src)] {
                row.transform.position = r.new_local_pos.to_array();
                block_soa::replace_row(
                    w.spatial.arena.block_bytes_mut(to.block_id),
                    to.row_index as usize,
                    row,
                );
                let loc = &mut w.registry.locations[r.entity.index as usize];
                loc.block_id = to.block_id;
                loc.row_index = to.row_index;
                loc.set_chunk_coord(r.to_chunk);
            }
            return true;
        }
        false
    }
}
