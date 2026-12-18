//! Value Spaces (`FValueSpace`) and Bone Space Transformers (`Transformers/BoneSpace.h`).
//! Enables UE6 Local Space, Component Space, and Mixed Space (`MeshRotation` / `RootRotation`)
//! conversions for rotation-space-aware pose blending.

use glam::Quat;
use serde::{Deserialize, Serialize};

/// Primary space in which pose values live (`UE::UAF::EValueSpaceType`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueSpaceType {
    None,
    #[default]
    Local,
    Component,
    Mixed,
    Ai,
}

/// Bitflags for `ValueSpaceType::Mixed` (`UE::UAF::EMixedSpaceFlags`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MixedSpaceFlags(pub u16);

impl MixedSpaceFlags {
    pub const NONE: Self = Self(0x0000);
    pub const MESH_ROTATION: Self = Self(0x0010);
    pub const MESH_SCALE: Self = Self(0x0020);
    pub const ROOT_ROTATION: Self = Self(0x0040);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Encapsulates pose value space + additive flag (`UE::UAF::FValueSpace`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ValueSpace {
    pub kind: ValueSpaceType,
    pub mixed: MixedSpaceFlags,
    pub additive: bool,
}

impl ValueSpace {
    pub const LOCAL: Self = Self {
        kind: ValueSpaceType::Local,
        mixed: MixedSpaceFlags::NONE,
        additive: false,
    };
    pub const COMPONENT: Self = Self {
        kind: ValueSpaceType::Component,
        mixed: MixedSpaceFlags::NONE,
        additive: false,
    };
    pub const MESH_ROTATION: Self = Self {
        kind: ValueSpaceType::Mixed,
        mixed: MixedSpaceFlags::MESH_ROTATION,
        additive: false,
    };
}

/// Blend rotation space selector (`UE::UAF::UAFBlendRotationSpace`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendRotationSpace {
    #[default]
    Local,
    /// Rotations are promoted to component/mesh rotation space before slerp,
    /// eliminating parent spine twist leakage on upper-body layered blends.
    MeshSpace,
}

/// Stateless bone-space conversion helpers (`UE::UAF::Transformers::FBoneSpace`).
/// Requires parent indices to be strictly topological (`parent < child`).
pub struct BoneSpace;

impl BoneSpace {
    /// Converts local-space joint rotations into mesh/component rotation space (`LocalToMeshRotation`).
    pub fn local_to_mesh_rotation(local: &[Quat], parents: &[Option<u16>], out: &mut [Quat]) {
        debug_assert_eq!(local.len(), out.len());
        for i in 0..local.len() {
            out[i] = match parents.get(i).copied().flatten() {
                Some(p) if usize::from(p) < i => (out[usize::from(p)] * local[i]).normalize(),
                _ => local[i].normalize(),
            };
        }
    }

    /// Converts mesh/component rotation space back into parent-local rotations (`MeshRotationToLocal`).
    pub fn mesh_rotation_to_local(mesh: &[Quat], parents: &[Option<u16>], out: &mut [Quat]) {
        debug_assert_eq!(mesh.len(), out.len());
        // Walk child-to-parent so `out` may alias `mesh` in place safely when copied first.
        for i in (0..mesh.len()).rev() {
            out[i] = match parents.get(i).copied().flatten() {
                Some(p) if usize::from(p) < i => {
                    (mesh[usize::from(p)].conjugate() * mesh[i]).normalize()
                }
                _ => mesh[i].normalize(),
            };
        }
    }

    /// Converts local rotations into root-relative rotation space (`LocalToRootRotation`:
    /// ignores bone 0 root rotation so root corrections do not leak into blended upper body).
    pub fn local_to_root_rotation(local: &[Quat], parents: &[Option<u16>], out: &mut [Quat]) {
        debug_assert_eq!(local.len(), out.len());
        for i in 0..local.len() {
            if i == 0 {
                out[0] = Quat::IDENTITY;
                continue;
            }
            out[i] = match parents.get(i).copied().flatten() {
                Some(p) if usize::from(p) < i => (out[usize::from(p)] * local[i]).normalize(),
                _ => local[i].normalize(),
            };
        }
    }
}
