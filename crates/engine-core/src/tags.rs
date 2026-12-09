use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};

/// 128-bit high-frequency entity tag bitmask.
/// Determines how every subsystem (Streaming, Physics, Mover, UAF, Rendering)
/// processes an entity in O(1) bitwise operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Pod, Zeroable)]
#[repr(transparent)]
pub struct EntityTags(pub u128);

impl EntityTags {
    pub const NONE: Self = Self(0);

    // Spatial & Streaming (bits 0..7)
    pub const MOVABLE: Self          = Self(1 << 0);
    pub const SPATIALLY_LOADED: Self = Self(1 << 1);
    pub const HLOD_PROXY: Self       = Self(1 << 2);
    pub const PERSISTENT: Self       = Self(1 << 3);
    pub const STREAMING_SOURCE: Self = Self(1 << 4);

    // Physics (bits 8..15)
    pub const PHYSICS_CAPABLE: Self  = Self(1 << 8);
    pub const PHYSICS_ACTIVE: Self   = Self(1 << 9);
    pub const KINEMATIC: Self        = Self(1 << 10);
    pub const DYNAMIC_BODY: Self     = Self(1 << 11);
    pub const STATIC_COLLIDER: Self  = Self(1 << 12);
    pub const RAGDOLL: Self          = Self(1 << 13);

    // Animation & Mover (bits 16..23)
    pub const HAS_SKELETON: Self     = Self(1 << 16);
    pub const UAF_ACTIVE: Self       = Self(1 << 17);
    pub const MOVER_ENABLED: Self    = Self(1 << 18);
    pub const MOTION_MATCHING: Self  = Self(1 << 19);
    pub const MOTION_WARPING: Self   = Self(1 << 20);

    // Rendering & Lighting (bits 24..39)
    pub const VISIBLE: Self          = Self(1 << 24);
    pub const CAST_SHADOW: Self      = Self(1 << 25);
    pub const OUTLINE: Self          = Self(1 << 26);
    pub const CLUSTER_LOD: Self      = Self(1 << 27);
    pub const VOXEL_FOLIAGE: Self    = Self(1 << 28);
    pub const LIGHT: Self            = Self(1 << 29);
    pub const LIGHT_INFINITE: Self   = Self(1 << 30);
    pub const EMITTER: Self          = Self(1 << 31);
    pub const TRANSPARENT: Self      = Self(1 << 32);
    pub const WATER_EFFECT: Self     = Self(1 << 33);
    pub const TOON_SHADING: Self     = Self(1 << 34);
    pub const WIND_ANIMATED: Self    = Self(1 << 35);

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
