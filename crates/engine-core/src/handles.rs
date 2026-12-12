use bytemuck::{Pod, Zeroable};
use glam::{DVec3, Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::any::TypeId;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

/// 64-bit generational entity handle. External systems (Mover, UAF, Physics,
/// SceneGraph, UI, RenderSnapshot) store only `EntityId` and never raw pointers
/// into chunk memory blocks, guaranteeing stability across cross-chunk migrations.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Pod, Zeroable,
)]
#[repr(C)]
pub struct EntityId {
    pub index: u32,
    pub generation: u32,
}

impl EntityId {
    pub const INVALID: Self = Self {
        index: u32::MAX,
        generation: 0,
    };

    #[inline]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.index != u32::MAX
    }

    #[inline]
    pub const fn to_u64(self) -> u64 {
        ((self.generation as u64) << 32) | (self.index as u64)
    }

    #[inline]
    pub const fn from_u64(v: u64) -> Self {
        Self {
            index: v as u32,
            generation: (v >> 32) as u32,
        }
    }
}

/// Stable 64-bit asset identifier (path/content hash or registry assigned).
/// Entities only store asset locations/handles, never asset payloads.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    Pod,
    Zeroable,
)]
#[repr(transparent)]
pub struct AssetId(pub u64);

impl AssetId {
    pub const INVALID: Self = Self(0);

    #[inline]
    pub fn from_path(path: &str) -> Self {
        // FNV-1a 64-bit deterministic hash across runs/platforms
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in path.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Self(h.max(1))
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

/// Strongly typed, zero-overhead handle to an asset stored in `AssetRegistry`.
#[repr(transparent)]
pub struct AssetHandle<T: 'static> {
    pub id: AssetId,
    _marker: PhantomData<fn() -> T>,
}

impl<T: 'static> Clone for AssetHandle<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: 'static> Copy for AssetHandle<T> {}
impl<T: 'static> std::fmt::Debug for AssetHandle<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AssetHandle<{}>({:#018x})",
            std::any::type_name::<T>(),
            self.id.0
        )
    }
}
impl<T: 'static> PartialEq for AssetHandle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl<T: 'static> Eq for AssetHandle<T> {}
impl<T: 'static> Hash for AssetHandle<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}
impl<T: 'static> Default for AssetHandle<T> {
    fn default() -> Self {
        Self::INVALID
    }
}

impl<T: 'static> AssetHandle<T> {
    pub const INVALID: Self = Self {
        id: AssetId::INVALID,
        _marker: PhantomData,
    };

    #[inline]
    pub const fn new(id: AssetId) -> Self {
        Self {
            id,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn from_path(path: &str) -> Self {
        Self::new(AssetId::from_path(path))
    }

    #[inline]
    pub fn untyped(self) -> UntypedAssetRef {
        UntypedAssetRef {
            type_id: TypeId::of::<T>(),
            id: self.id,
        }
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.id.is_valid()
    }
}

/// Type-erased asset reference slot stored on entities for open extensibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UntypedAssetRef {
    pub type_id: TypeId,
    pub id: AssetId,
}

impl UntypedAssetRef {
    pub fn of<T: 'static>(handle: AssetHandle<T>) -> Self {
        handle.untyped()
    }

    pub fn cast<T: 'static>(self) -> Option<AssetHandle<T>> {
        (self.type_id == TypeId::of::<T>()).then_some(AssetHandle::new(self.id))
    }
}

/// Chunk-local or world-space transform (Pod-friendly for SoA 64 KiB chunk blocks).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Pod, Zeroable)]
#[repr(C)]
pub struct Transform {
    pub position: [f32; 3],
    pub _pad0: f32,
    pub rotation: [f32; 4], // xyzw quaternion
    pub scale: [f32; 3],
    pub _pad1: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self {
        position: [0.0, 0.0, 0.0],
        _pad0: 0.0,
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0, 1.0, 1.0],
        _pad1: 0.0,
    };

    #[inline]
    pub fn from_trs(position: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self {
            position: position.to_array(),
            _pad0: 0.0,
            rotation: rotation.normalize().to_array(),
            scale: scale.to_array(),
            _pad1: 0.0,
        }
    }

    #[inline]
    pub fn from_translation(position: Vec3) -> Self {
        Self::from_trs(position, Quat::IDENTITY, Vec3::ONE)
    }

    #[inline]
    pub fn from_mat4(mat: Mat4) -> Self {
        let (scale, rotation, translation) = mat.to_scale_rotation_translation();
        Self::from_trs(translation, rotation, scale)
    }

    #[inline]
    pub fn pos(&self) -> Vec3 {
        Vec3::from_array(self.position)
    }

    #[inline]
    pub fn rot(&self) -> Quat {
        Quat::from_array(self.rotation).normalize()
    }

    #[inline]
    pub fn scl(&self) -> Vec3 {
        Vec3::from_array(self.scale)
    }

    #[inline]
    pub fn to_mat4(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scl(), self.rot(), self.pos())
    }

    /// Convert chunk-local transform to camera-relative float32 model matrix
    /// using double-precision chunk origin to eliminate large-world jitter.
    #[inline]
    pub fn to_camera_relative_mat4(&self, chunk_origin: DVec3, camera_origin: DVec3) -> Mat4 {
        let world_pos = chunk_origin + self.pos().as_dvec3();
        let rel = (world_pos - camera_origin).as_vec3();
        Mat4::from_scale_rotation_translation(self.scl(), self.rot(), rel)
    }
}
