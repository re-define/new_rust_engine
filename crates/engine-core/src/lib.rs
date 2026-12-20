//! Core foundational primitives: generational `EntityId`, 128-bit `EntityTags`,
//! typed `AssetHandle<T>`, and pre-allocated 64 KiB `WorldMemoryArena` block pool.

pub mod arena;
pub mod handles;
pub mod motion;
pub mod system_graph;
pub mod tags;
pub mod time;

pub use arena::{BlockHeader, BlockId, CHUNK_BLOCK_ALIGN, CHUNK_BLOCK_BYTES, WorldMemoryArena};
pub use handles::{
    AssetHandle, AssetId, EntityId, FNV1A_64_OFFSET, Transform, UntypedAssetRef, fnv1a_64,
    fnv1a_64_extend,
};
pub use tags::{EntityTags, TagRegistry, tag_registry};
pub mod trace;

/// Deterministic SplitMix64 64-bit hash mixer.
#[inline]
pub const fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
