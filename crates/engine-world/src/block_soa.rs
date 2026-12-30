//! Cache-line aligned SoA layout inside each pre-allocated 64 KiB `WorldMemoryArena` block.
//! Only spatial data moves across cells. Optional components remain in their pages.

use bytemuck::Pod;
use engine_core::{BlockHeader, CHUNK_BLOCK_BYTES, EntityId, EntityTags, Transform};

pub const BLOCK_ENTITY_CAPACITY: usize = 816;

const OFF_IDS: usize = 64;
const OFF_TAGS: usize = OFF_IDS + BLOCK_ENTITY_CAPACITY * std::mem::size_of::<EntityId>();
const OFF_TRANSFORMS: usize = OFF_TAGS + BLOCK_ENTITY_CAPACITY * std::mem::size_of::<EntityTags>();
const OFF_BOUNDS: usize = OFF_TRANSFORMS + BLOCK_ENTITY_CAPACITY * std::mem::size_of::<Transform>();
const TOTAL_USED: usize = OFF_BOUNDS + BLOCK_ENTITY_CAPACITY * std::mem::size_of::<[f32; 4]>();

const _: () = assert!(std::mem::size_of::<BlockHeader>() == 64);
const _: () = assert!(OFF_IDS.is_multiple_of(64));
const _: () = assert!(OFF_TAGS.is_multiple_of(64));
const _: () = assert!(OFF_TRANSFORMS.is_multiple_of(64));
const _: () = assert!(OFF_BOUNDS.is_multiple_of(64));
const _: () = assert!(TOTAL_USED <= CHUNK_BLOCK_BYTES);

/// Row snapshot extracted from or written into a 64 KiB SoA block (used during spawn & migration).
#[derive(Clone, Copy, Debug)]
pub struct EntityRowData {
    pub id: EntityId,
    pub tags: EntityTags,
    pub transform: Transform,
    pub bounds: [f32; 4], // xyz local center, w radius
}

#[inline]
fn col_ref<T: Pod>(block: &[u8; CHUNK_BLOCK_BYTES], offset: usize, count: usize) -> &[T] {
    let bytes = count * std::mem::size_of::<T>();
    bytemuck::cast_slice(&block[offset..offset + bytes])
}

#[inline]
fn col_mut<T: Pod>(block: &mut [u8; CHUNK_BLOCK_BYTES], offset: usize, count: usize) -> &mut [T] {
    let bytes = count * std::mem::size_of::<T>();
    bytemuck::cast_slice_mut(&mut block[offset..offset + bytes])
}

#[inline]
pub fn block_count(block: &[u8; CHUNK_BLOCK_BYTES]) -> usize {
    let header: &BlockHeader = bytemuck::from_bytes(&block[0..64]);
    header.count as usize
}

#[inline]
pub fn ids(block: &[u8; CHUNK_BLOCK_BYTES]) -> &[EntityId] {
    col_ref(block, OFF_IDS, block_count(block))
}
#[inline]
pub fn tags(block: &[u8; CHUNK_BLOCK_BYTES]) -> &[EntityTags] {
    col_ref(block, OFF_TAGS, block_count(block))
}
#[inline]
pub fn tags_mut(block: &mut [u8; CHUNK_BLOCK_BYTES]) -> &mut [EntityTags] {
    let n = block_count(block);
    col_mut(block, OFF_TAGS, n)
}
#[inline]
pub fn ids_and_tags_mut(block: &mut [u8; CHUNK_BLOCK_BYTES]) -> (&[EntityId], &mut [EntityTags]) {
    let n = block_count(block);
    let (head, tail) = block.split_at_mut(OFF_TAGS);
    let id_bytes = n * std::mem::size_of::<EntityId>();
    let tag_bytes = n * std::mem::size_of::<EntityTags>();
    (
        bytemuck::cast_slice(&head[OFF_IDS..OFF_IDS + id_bytes]),
        bytemuck::cast_slice_mut(&mut tail[..tag_bytes]),
    )
}
#[inline]
pub fn transforms(block: &[u8; CHUNK_BLOCK_BYTES]) -> &[Transform] {
    col_ref(block, OFF_TRANSFORMS, block_count(block))
}
#[inline]
pub fn transforms_mut(block: &mut [u8; CHUNK_BLOCK_BYTES]) -> &mut [Transform] {
    let n = block_count(block);
    col_mut(block, OFF_TRANSFORMS, n)
}
#[inline]
pub fn bounds(block: &[u8; CHUNK_BLOCK_BYTES]) -> &[[f32; 4]] {
    col_ref(block, OFF_BOUNDS, block_count(block))
}
pub fn read_row(block: &[u8; CHUNK_BLOCK_BYTES], row: usize) -> EntityRowData {
    let n = block_count(block);
    assert!(row < n, "row {row} out of range ({n})");
    EntityRowData {
        id: col_ref::<EntityId>(block, OFF_IDS, n)[row],
        tags: col_ref::<EntityTags>(block, OFF_TAGS, n)[row],
        transform: col_ref::<Transform>(block, OFF_TRANSFORMS, n)[row],
        bounds: col_ref::<[f32; 4]>(block, OFF_BOUNDS, n)[row],
    }
}

/// Fill a hole with a row taken from another block of the same spatial owner.
pub(crate) fn replace_row(block: &mut [u8; CHUNK_BLOCK_BYTES], row: usize, data: EntityRowData) {
    let n = block_count(block);
    col_mut::<EntityId>(block, OFF_IDS, n)[row] = data.id;
    col_mut::<EntityTags>(block, OFF_TAGS, n)[row] = data.tags;
    col_mut::<Transform>(block, OFF_TRANSFORMS, n)[row] = data.transform;
    col_mut::<[f32; 4]>(block, OFF_BOUNDS, n)[row] = data.bounds;
    let header: &mut BlockHeader = bytemuck::from_bytes_mut(&mut block[..64]);
    header.version = header.version.wrapping_add(1);
}

/// Append a row at the tail of a 64 KiB SoA block, returning its row index or `None` if full.
pub fn push_row(block: &mut [u8; CHUNK_BLOCK_BYTES], row: EntityRowData) -> Option<u16> {
    let cur = block_count(block);
    if cur >= BLOCK_ENTITY_CAPACITY {
        return None;
    }
    let next = cur + 1;
    col_mut::<EntityId>(block, OFF_IDS, next)[cur] = row.id;
    col_mut::<EntityTags>(block, OFF_TAGS, next)[cur] = row.tags;
    col_mut::<Transform>(block, OFF_TRANSFORMS, next)[cur] = row.transform;
    col_mut::<[f32; 4]>(block, OFF_BOUNDS, next)[cur] = row.bounds;

    let header: &mut BlockHeader = bytemuck::from_bytes_mut(&mut block[0..64]);
    header.count = next as u16;
    header.version = header.version.wrapping_add(1);
    Some(cur as u16)
}

/// Swap-remove `row` from a 64 KiB SoA block to maintain dense zero-hole packing.
/// Returns `Some(moved_entity_id)` if the tail entity was relocated into `row`.
pub fn swap_remove_row(block: &mut [u8; CHUNK_BLOCK_BYTES], row: usize) -> Option<EntityId> {
    let n = block_count(block);
    assert!(row < n, "swap_remove_row {row} out of range ({n})");
    let last = n - 1;
    let moved = if row != last {
        let tail = read_row(block, last);
        col_mut::<EntityId>(block, OFF_IDS, n)[row] = tail.id;
        col_mut::<EntityTags>(block, OFF_TAGS, n)[row] = tail.tags;
        col_mut::<Transform>(block, OFF_TRANSFORMS, n)[row] = tail.transform;
        col_mut::<[f32; 4]>(block, OFF_BOUNDS, n)[row] = tail.bounds;
        Some(tail.id)
    } else {
        None
    };

    let header: &mut BlockHeader = bytemuck::from_bytes_mut(&mut block[0..64]);
    header.count = last as u16;
    header.version = header.version.wrapping_add(1);
    moved
}
