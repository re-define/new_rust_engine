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
}
