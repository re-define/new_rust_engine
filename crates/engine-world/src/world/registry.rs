//! Stable identities independent of spatial and component row indices.
use super::{BlockId, EntityId, IVec3};
use crate::SystemActivity;

const LOC_FLAG_ALIVE: u8 = 1 << 0;
const LOC_FLAG_PERSISTENT: u8 = 1 << 1;
const LOC_FLAG_AUTHORED: u8 = 1 << 2;
const LOC_FLAG_MOVED: u8 = 1 << 3;
pub(crate) const SOURCE_ROW_MASK: u32 = (1u32 << 28) - 1;
const SOURCE_LAYER_SHIFT: u32 = 28;

/// Global O(1) indirection table entry mapping `EntityId.index -> (chunk, 64 KiB block, row)`.
///
/// Exactly **32 bytes** per entry. A Vec does not guarantee cache-line alignment:
/// - `chunk_xyz: [i16; 3]` spans `-32,768..=32,767` chunks (`±4,194 km` horizontally at 128 m cells).
/// - `source_packed: u32` packs `source_row` (`28 bits`, up to 268M rows) and `source_layer` (`4 bits`).
/// - `table: u16` supports up to 65,535 distinct ECS archetypes; `page: u32` supports 4B pages.
/// - `flags: u8` packs `(alive, persistent, authored, moved)` and `activity_bits: u8` packs `SystemActivity`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EntityLocation {
    pub generation: u32,
    pub block_id: BlockId,
    pub(crate) page: u32,
    source_packed: u32,
    chunk_xyz: [i16; 3],
    pub row_index: u16,
    pub(crate) table: u16,
    pub(crate) table_row: u16,
    flags: u8,
    activity_bits: u8,
    _reserved: u16,
}

const _: () = assert!(std::mem::size_of::<EntityLocation>() == 32);

impl EntityLocation {
    #[inline]
    pub const fn is_alive(&self) -> bool {
        (self.flags & LOC_FLAG_ALIVE) != 0
    }

    #[inline]
    pub(crate) fn set_alive(&mut self, alive: bool) {
        if alive {
            self.flags |= LOC_FLAG_ALIVE;
        } else {
            self.flags &= !LOC_FLAG_ALIVE;
        }
    }

    #[inline]
    pub const fn is_persistent(&self) -> bool {
        (self.flags & LOC_FLAG_PERSISTENT) != 0
    }

    #[inline]
    pub(crate) fn set_persistent(&mut self, persistent: bool) {
        if persistent {
            self.flags |= LOC_FLAG_PERSISTENT;
        } else {
            self.flags &= !LOC_FLAG_PERSISTENT;
        }
    }

    #[inline]
    pub const fn is_authored(&self) -> bool {
        (self.flags & LOC_FLAG_AUTHORED) != 0
    }

    #[inline]
    pub(super) fn mark_moved(&mut self) {
        self.flags |= LOC_FLAG_MOVED;
    }

    pub(super) fn moved(&self) -> bool {
        self.flags & LOC_FLAG_MOVED != 0
    }

    #[inline]
    pub(crate) fn set_authored(&mut self, authored: bool) {
        self.flags &= !LOC_FLAG_MOVED;
        if authored {
            self.flags |= LOC_FLAG_AUTHORED;
        } else {
            self.flags &= !LOC_FLAG_AUTHORED;
        }
    }

    #[inline]
    pub const fn chunk_coord(&self) -> IVec3 {
        IVec3::new(
            self.chunk_xyz[0] as i32,
            self.chunk_xyz[1] as i32,
            self.chunk_xyz[2] as i32,
        )
    }

    #[inline]
    pub(crate) fn supports_chunk(coord: IVec3) -> bool {
        coord
            .to_array()
            .into_iter()
            .all(|v| i16::try_from(v).is_ok())
    }

    #[inline]
    pub(crate) fn set_chunk_coord(&mut self, coord: IVec3) {
        debug_assert!(
            Self::supports_chunk(coord),
            "chunk coordinate {coord:?} exceeds 16-bit chunk index range"
        );
        self.chunk_xyz = coord.to_array().map(|v| v as i16);
    }

    #[inline]
    pub const fn activity(&self) -> SystemActivity {
        SystemActivity::from_bits(self.activity_bits)
    }

    #[inline]
    pub(crate) fn set_activity(&mut self, activity: SystemActivity) {
        self.activity_bits = activity.to_bits();
    }

    #[inline]
    pub(super) const fn source_row(&self) -> u32 {
        self.source_packed & SOURCE_ROW_MASK
    }

    #[inline]
    pub(super) const fn source_layer(&self) -> u8 {
        (self.source_packed >> SOURCE_LAYER_SHIFT) as u8
    }

    #[inline]
    pub(super) fn set_source(&mut self, row: u32, layer: u8) {
        debug_assert!(row <= SOURCE_ROW_MASK, "source_row exceeds 28-bit range");
        debug_assert!(layer < 16, "source_layer exceeds 4-bit range");
        self.source_packed =
            (row & SOURCE_ROW_MASK) | ((u32::from(layer & 0x0F)) << SOURCE_LAYER_SHIFT);
    }

    /// Signature, page and row are stable during runtime spatial migration.
    #[inline]
    pub const fn archetype_row(&self) -> Option<(u32, u32, u16)> {
        if self.table != 0 {
            Some((self.table as u32, self.page, self.table_row))
        } else {
            None
        }
    }
}

impl Default for EntityLocation {
    fn default() -> Self {
        Self {
            generation: 1,
            block_id: BlockId::INVALID,
            page: 0,
            source_packed: 0,
            chunk_xyz: [0; 3],
            row_index: 0,
            table: 0,
            table_row: 0,
            flags: 0,
            activity_bits: SystemActivity::ALL.to_bits(),
            _reserved: 0,
        }
    }
}

#[derive(Default)]
pub struct EntityRegistry {
    pub(crate) locations: Vec<EntityLocation>,
    free_entity_indices: Vec<u32>,
}

impl EntityRegistry {
    #[inline]
    pub fn location(&self, id: EntityId) -> Option<&EntityLocation> {
        self.locations
            .get(id.index as usize)
            .filter(|l| l.is_alive() && l.generation == id.generation)
    }

    pub fn slots(&self) -> &[EntityLocation] {
        &self.locations
    }

    pub(super) fn allocate(&mut self) -> EntityId {
        if let Some(idx) = self.free_entity_indices.pop() {
            let loc = &mut self.locations[idx as usize];
            loc.set_alive(true);
            EntityId::new(idx, loc.generation)
        } else {
            let idx = self.locations.len() as u32;
            let mut loc = EntityLocation::default();
            loc.set_alive(true);
            self.locations.push(loc);
            EntityId::new(idx, 1)
        }
    }

    // Hidden rows own an index but must fail every public generation check.
    pub(super) fn reserve(&mut self) -> EntityId {
        let id = self.allocate();
        self.locations[id.index as usize].set_alive(false);
        id
    }
    pub(super) fn cancel_reserved(&mut self, id: EntityId) {
        let loc = &mut self.locations[id.index as usize];
        debug_assert!(!loc.is_alive() && loc.generation == id.generation);
        loc.set_alive(true);
        self.retire(id);
    }
    pub(super) fn retire(&mut self, id: EntityId) {
        let entry = &mut self.locations[id.index as usize];
        debug_assert!(entry.is_alive() && entry.generation == id.generation);
        debug_assert_eq!(entry.table, 0);
        entry.set_alive(false);
        entry.block_id = BlockId::INVALID;
        // Retire an exhausted slot permanently. Never alias a stale or synthetic handle.
        if entry.generation < EntityId::SYNTHETIC_BIT - 1 {
            entry.generation += 1;
            self.free_entity_indices.push(id.index);
        }
    }
}
