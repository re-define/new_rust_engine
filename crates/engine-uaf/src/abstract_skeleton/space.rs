//! Bone Space Transformers (`Transformers/BoneSpace.h`) for rotation-space-aware pose blending.

use glam::Quat;
use serde::{Deserialize, Serialize};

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
            out[i] = Self::to_mesh_at(i, local[i], parents, out);
        }
    }

    /// Converts mesh/component rotation space back into parent-local rotations (`MeshRotationToLocal`).
    pub fn mesh_rotation_to_local(mesh: &[Quat], parents: &[Option<u16>], out: &mut [Quat]) {
        debug_assert_eq!(mesh.len(), out.len());
        for i in (0..mesh.len()).rev() {
            out[i] = Self::to_local_at(i, mesh, parents);
        }
    }

    /// Requires the parent mesh rotation to have already been written.
    #[inline]
    pub(crate) fn to_mesh_at(
        i: usize,
        local: Quat,
        parents: &[Option<u16>],
        mesh: &[Quat],
    ) -> Quat {
        match parents.get(i).copied().flatten() {
            Some(p) if usize::from(p) < i => (mesh[usize::from(p)] * local).normalize(),
            _ => local.normalize(),
        }
    }

    /// For in-place conversion, consume children before replacing their parent.
    #[inline]
    pub(crate) fn to_local_at(i: usize, mesh: &[Quat], parents: &[Option<u16>]) -> Quat {
        match parents.get(i).copied().flatten() {
            Some(p) if usize::from(p) < i => {
                (mesh[usize::from(p)].conjugate() * mesh[i]).normalize()
            }
            _ => mesh[i].normalize(),
        }
    }
}
