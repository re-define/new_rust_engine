//! Stable identities independent of spatial and component row indices.
use super::{BlockId, EntityId, IVec3};

/// Global O(1) indirection table entry mapping `EntityId.index -> (chunk, 64 KiB block, row)`.
#[derive(Clone, Copy, Debug)]
pub struct EntityLocation {
    pub generation: u32,
    pub alive: bool,
    pub persistent: bool,
    pub chunk_coord: IVec3,
    pub block_id: BlockId,
    pub row_index: u16,
    pub(super) source_row: u32,
    // Optional ECS columns use their own swap-remove order, independent of spatial rows.
    pub(crate) table: u32,
    pub(crate) page: u32,
    pub(crate) table_row: u16,
    pub(crate) authored: bool,
    pub activity: crate::SystemActivity,
}

impl EntityLocation {
    /// Signature, page and row are stable during runtime spatial migration.
    pub fn archetype_row(&self) -> Option<(u32, u32, u16)> {
        (self.table != 0).then_some((self.table, self.page, self.table_row))
    }
    pub fn is_authored(&self) -> bool {
        self.authored
    }
    pub fn simulation_active(&self) -> bool {
        self.activity.any()
    }
}

impl Default for EntityLocation {
    fn default() -> Self {
        Self {
            generation: 1,
            alive: false,
            persistent: false,
            chunk_coord: IVec3::ZERO,
            block_id: BlockId::INVALID,
            row_index: 0,
            source_row: 0,
            table: 0,
            page: 0,
            table_row: 0,
            authored: false,
            activity: crate::SystemActivity::ALL,
        }
    }
}

#[derive(Default)]
pub struct EntityRegistry {
    pub(crate) locations: Vec<EntityLocation>,
    free_entity_indices: Vec<u32>,
}

impl EntityRegistry {
    pub fn location(&self, id: EntityId) -> Option<&EntityLocation> {
        self.locations
            .get(id.index as usize)
            .filter(|l| l.alive && l.generation == id.generation)
    }

    pub fn slots(&self) -> &[EntityLocation] {
        &self.locations
    }

    pub(super) fn allocate(&mut self) -> EntityId {
        if let Some(idx) = self.free_entity_indices.pop() {
            let loc = &mut self.locations[idx as usize];
            loc.alive = true;
            EntityId::new(idx, loc.generation)
        } else {
            let idx = self.locations.len() as u32;
            self.locations.push(EntityLocation {
                generation: 1,
                alive: true,
                ..Default::default()
            });
            EntityId::new(idx, 1)
        }
    }

    // Hidden rows own an index but must fail every public generation check.
    pub(super) fn reserve(&mut self) -> EntityId {
        let id = self.allocate();
        self.locations[id.index as usize].alive = false;
        id
    }
    pub(super) fn cancel_reserved(&mut self, id: EntityId) {
        let loc = &mut self.locations[id.index as usize];
        debug_assert!(!loc.alive && loc.generation == id.generation);
        loc.alive = true;
        self.retire(id);
    }
    pub(super) fn retire(&mut self, id: EntityId) {
        let entry = &mut self.locations[id.index as usize];
        debug_assert!(entry.alive && entry.generation == id.generation);
        debug_assert_eq!(entry.table, 0);
        entry.alive = false;
        entry.generation = entry.generation.wrapping_add(1).max(1);
        entry.block_id = BlockId::INVALID;
        self.free_entity_indices.push(id.index);
    }
}
