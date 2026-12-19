use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};
use std::sync::{OnceLock, RwLock};

/// 128-bit high-frequency entity tag bitmask.
/// Bits `0..40` are reserved for core engine spatial/simulation/rendering flags;
/// bits `40..128` (88 slots) are dynamically allocated via [`TagRegistry`] so
/// games and plugins can register custom tags without silent bit collisions.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Pod, Zeroable,
)]
#[repr(transparent)]
pub struct EntityTags(pub u128);

impl EntityTags {
    pub const NONE: Self = Self(0);
    /// First bit index managed by [`TagRegistry`] for game/plugin custom tags.
    pub const CUSTOM_BIT_START: u32 = 40;
    /// Exclusive upper bound on valid bit indices (`u128::BITS`).
    pub const BIT_LIMIT: u32 = u128::BITS;

    // Spatial & Streaming (bits 0..7)
    pub const MOVABLE: Self = Self(1 << 0);
    pub const SPATIALLY_LOADED: Self = Self(1 << 1);
    /// An authored World cell overlay. Render HLOD pages have no entity tags.
    pub const PROXY_LAYER: Self = Self(1 << 2);
    pub const PERSISTENT: Self = Self(1 << 3);

    // Physics (bits 8..15)
    pub const PHYSICS_CAPABLE: Self = Self(1 << 8);
    pub const PHYSICS_ACTIVE: Self = Self(1 << 9);
    pub const KINEMATIC: Self = Self(1 << 10);
    pub const DYNAMIC_BODY: Self = Self(1 << 11);
    pub const STATIC_COLLIDER: Self = Self(1 << 12);

    // Animation & Mover (bits 16..23)
    pub const HAS_SKELETON: Self = Self(1 << 16);
    pub const UAF_ACTIVE: Self = Self(1 << 17);
    pub const MOVER_ENABLED: Self = Self(1 << 18);

    // Rendering & Lighting (bits 24..39)
    pub const VISIBLE: Self = Self(1 << 24);
    pub const CAST_SHADOW: Self = Self(1 << 25);
    /// Explicit indexed draw, even when the mesh also has a cluster hierarchy.
    pub const TRADITIONAL_MESH: Self = Self(1 << 26);
    pub const CLUSTER_LOD: Self = Self(1 << 27);
    pub const VOXEL_FOLIAGE: Self = Self(1 << 28);
    pub const LIGHT: Self = Self(1 << 29);
    pub const LIGHT_INFINITE: Self = Self(1 << 30);
    pub const WIND_ANIMATED: Self = Self(1 << 35);

    /// Built-in core engine tags with their canonical diagnostic names.
    pub const BUILTIN_NAMES: &'static [(Self, &'static str)] = &[
        (Self::MOVABLE, "MOVABLE"),
        (Self::SPATIALLY_LOADED, "SPATIALLY_LOADED"),
        (Self::PROXY_LAYER, "PROXY_LAYER"),
        (Self::PERSISTENT, "PERSISTENT"),
        (Self::PHYSICS_CAPABLE, "PHYSICS_CAPABLE"),
        (Self::PHYSICS_ACTIVE, "PHYSICS_ACTIVE"),
        (Self::KINEMATIC, "KINEMATIC"),
        (Self::DYNAMIC_BODY, "DYNAMIC_BODY"),
        (Self::STATIC_COLLIDER, "STATIC_COLLIDER"),
        (Self::HAS_SKELETON, "HAS_SKELETON"),
        (Self::UAF_ACTIVE, "UAF_ACTIVE"),
        (Self::MOVER_ENABLED, "MOVER_ENABLED"),
        (Self::VISIBLE, "VISIBLE"),
        (Self::CAST_SHADOW, "CAST_SHADOW"),
        (Self::TRADITIONAL_MESH, "TRADITIONAL_MESH"),
        (Self::CLUSTER_LOD, "CLUSTER_LOD"),
        (Self::VOXEL_FOLIAGE, "VOXEL_FOLIAGE"),
        (Self::LIGHT, "LIGHT"),
        (Self::LIGHT_INFINITE, "LIGHT_INFINITE"),
        (Self::WIND_ANIMATED, "WIND_ANIMATED"),
    ];

    /// Register or look up a custom plugin/game tag in the global [`TagRegistry`].
    pub fn register_custom(name: &str) -> anyhow::Result<Self> {
        tag_registry().register(name)
    }

    /// Look up a previously registered custom or built-in tag by name.
    pub fn by_name(name: &str) -> Option<Self> {
        tag_registry().lookup(name)
    }

    #[inline]
    pub const fn from_bit(bit: u32) -> Option<Self> {
        if bit < Self::BIT_LIMIT {
            Some(Self(1u128 << bit))
        } else {
            None
        }
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    #[inline]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

/// Thread-safe registry allocating collision-free custom tag bits in `40..128`.
pub struct TagRegistry {
    inner: RwLock<TagRegistryState>,
}

struct TagRegistryState {
    by_name: HashMap<String, EntityTags>,
    by_bit: HashMap<u32, String>,
    next_bit: u32,
}

impl Default for TagRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl TagRegistry {
    pub fn new() -> Self {
        let mut by_name = HashMap::new();
        let mut by_bit = HashMap::new();
        for &(tag, name) in EntityTags::BUILTIN_NAMES {
            by_name.insert(name.to_owned(), tag);
            by_bit.insert(tag.0.trailing_zeros(), name.to_owned());
        }
        Self {
            inner: RwLock::new(TagRegistryState {
                by_name,
                by_bit,
                next_bit: EntityTags::CUSTOM_BIT_START,
            }),
        }
    }

    /// Idempotently allocate a unique bit in `40..128` for `name`.
    pub fn register(&self, name: &str) -> anyhow::Result<EntityTags> {
        anyhow::ensure!(!name.trim().is_empty(), "entity tag name cannot be empty");
        if let Some(&existing) = self.inner.read().unwrap().by_name.get(name) {
            return Ok(existing);
        }
        let mut state = self.inner.write().unwrap();
        if let Some(&existing) = state.by_name.get(name) {
            return Ok(existing);
        }
        anyhow::ensure!(
            state.next_bit < EntityTags::BIT_LIMIT,
            "EntityTags custom bit capacity ({}) exhausted while registering '{name}'",
            EntityTags::BIT_LIMIT - EntityTags::CUSTOM_BIT_START
        );
        let bit = state.next_bit;
        state.next_bit += 1;
        let tag = EntityTags(1u128 << bit);
        state.by_name.insert(name.to_owned(), tag);
        state.by_bit.insert(bit, name.to_owned());
        Ok(tag)
    }

    pub fn lookup(&self, name: &str) -> Option<EntityTags> {
        self.inner.read().unwrap().by_name.get(name).copied()
    }

    pub fn name_of_bit(&self, bit: u32) -> Option<String> {
        self.inner.read().unwrap().by_bit.get(&bit).cloned()
    }

    /// Format all set bits (built-in and registered custom tags) in bit order.
    pub fn describe(&self, tags: EntityTags) -> Vec<String> {
        let state = self.inner.read().unwrap();
        let mut rem = tags.0;
        let mut out = Vec::new();
        while rem != 0 {
            let bit = rem.trailing_zeros();
            rem &= rem - 1;
            if let Some(name) = state.by_bit.get(&bit) {
                out.push(name.clone());
            } else {
                out.push(format!("TAG_{bit}"));
            }
        }
        out
    }
}

/// Process-wide entity tag registry shared across engine and game/plugin crates.
pub fn tag_registry() -> &'static TagRegistry {
    static REGISTRY: OnceLock<TagRegistry> = OnceLock::new();
    REGISTRY.get_or_init(TagRegistry::new)
}

impl BitOr for EntityTags {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for EntityTags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for EntityTags {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for EntityTags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl Not for EntityTags {
    type Output = Self;
    #[inline]
    fn not(self) -> Self::Output {
        Self(!self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_tags_allocate_unique_non_colliding_bits() {
        let reg = TagRegistry::new();
        let a = reg.register("GAME_QUEST_TARGET").unwrap();
        let b = reg.register("GAME_INTERACTABLE").unwrap();
        assert_ne!(a, b);
        assert_eq!(reg.register("GAME_QUEST_TARGET").unwrap(), a);
        assert_eq!(reg.lookup("GAME_INTERACTABLE"), Some(b));
        assert!(a.0.trailing_zeros() >= EntityTags::CUSTOM_BIT_START);
        let desc = reg.describe(EntityTags::VISIBLE | a | b);
        assert!(desc.contains(&"VISIBLE".to_owned()));
        assert!(desc.contains(&"GAME_QUEST_TARGET".to_owned()));
        assert!(desc.contains(&"GAME_INTERACTABLE".to_owned()));
    }
}
