//! In-memory triangle cluster partitioning for legacy dynamic skinned/wind meshes.
//!
//! Static meshes no longer bake or cache `RT01` `.rtpl` files on disk — they build
//! Per-Page CLAS directly from `.ndag` v13 pages on the GPU. This module remains purely
//! in-memory for dynamic wind/skinned meshes until Phase 4 migrates them onto `.ndag`
//! `PAGE_FLAG_HAS_SKIN` cluster templates.

use crate::MeshAsset;
use anyhow::{Context, Result, ensure};
use engine_core::{ClusterRange, GeometryInput};
use std::collections::BTreeMap;

const LIMIT: usize = 128;

pub struct ClusterTemplate {
    ranges: Vec<ClusterRange>,
    pub vertices: Vec<u32>,
    indices: Vec<u8>,
}

impl ClusterTemplate {
    fn partition(mesh: &MeshAsset, source: &[u32]) -> Result<Self> {
        ensure!(
            !source.is_empty() && source.len().is_multiple_of(3),
            "invalid triangles in {}",
            mesh.name
        );
        let mut result = Self {
            ranges: vec![],
            vertices: vec![],
            indices: vec![],
        };
        let mut lookup = vec![(0usize, 0u8); mesh.positions.len()];
        let mut triangles = source.chunks_exact(3).peekable();
        while triangles.peek().is_some() {
            let stamp = result.ranges.len() + 1;
            let first_vertex = result.vertices.len();
            let first_index = result.indices.len();
            let mut count = 0;
            while count < LIMIT && result.vertices.len() - first_vertex <= LIMIT - 3 {
                let Some(tri) = triangles.next() else { break };
                for &v in tri {
                    let entry = lookup
                        .get_mut(v as usize)
                        .context("mesh index outside vertex array")?;
                    if entry.0 != stamp {
                        *entry = (stamp, (result.vertices.len() - first_vertex) as u8);
                        result.vertices.push(v);
                    }
                    result.indices.push(entry.1);
                }
                count += 1;
            }
            result.ranges.push(ClusterRange {
                first_vertex: first_vertex as u32,
                first_index: first_index as u32,
                vertices: (result.vertices.len() - first_vertex) as u32,
                triangles: count as u32,
            });
            while !result.indices.len().is_multiple_of(4) {
                result.indices.push(0);
            }
        }
        Ok(result)
    }

    /// Partition `mesh.indices` into <= 128-triangle / <= 128-vertex clusters in memory.
    pub fn from_mesh(mesh: &MeshAsset) -> Result<Self> {
        Self::partition(mesh, &mesh.indices)
    }

    /// An articulated shell can instance bind-space BLASes if and only if
    /// *every* triangle moves as a unit. A single seam joining two joints
    /// sends the whole primitive down the ordinary deformation path.
    pub fn rigid_parts(mesh: &MeshAsset) -> Result<Option<Vec<(u32, Self)>>> {
        if mesh.joints.len() != mesh.positions.len()
            || mesh.weights.len() != mesh.positions.len()
            || mesh.indices.is_empty()
            || !mesh.indices.len().is_multiple_of(3)
        {
            return Ok(None);
        }
        let mut bones = Vec::with_capacity(mesh.positions.len());
        for (&joints, &weights) in mesh.joints.iter().zip(&mesh.weights) {
            let packed = crate::pack_skin_vertex(joints, weights);
            let lanes = packed.weights_u8x4.to_le_bytes();
            let Some(i) = lanes.iter().position(|&w| w == 255) else {
                return Ok(None);
            };
            if lanes.iter().filter(|&&w| w != 0).count() != 1 || joints[i] > 255 {
                return Ok(None);
            }
            bones.push(u32::from(joints[i]));
        }
        let mut parts: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for tri in mesh.indices.chunks_exact(3) {
            let Some(&bone) = bones.get(tri[0] as usize) else {
                return Ok(None);
            };
            if tri[1..]
                .iter()
                .any(|&v| bones.get(v as usize) != Some(&bone))
            {
                return Ok(None);
            }
            parts.entry(bone).or_default().extend_from_slice(tri);
        }
        let mut templates = Vec::with_capacity(parts.len());
        for (bone, indices) in parts {
            templates.push((bone, Self::partition(mesh, &indices)?));
        }
        Ok(Some(templates))
    }

    pub fn ranges(&self) -> &[ClusterRange] {
        &self.ranges
    }

    pub fn indices(&self) -> &[u8] {
        &self.indices
    }

    pub fn append(&self, mesh: &MeshAsset, data: &mut GeometryInput) {
        let first_index = data.indices.len() as u32;
        let first_vertex = data.positions.len() as u32;
        data.clusters
            .extend(self.ranges.iter().map(|r| ClusterRange {
                first_index: first_index + r.first_index,
                first_vertex: first_vertex + r.first_vertex,
                ..*r
            }));
        data.mesh_counts.push(self.ranges.len() as u32);
        data.positions
            .extend(self.vertices.iter().map(|&i| mesh.positions[i as usize]));
        data.indices.extend_from_slice(&self.indices);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_triangle_keeps_index_padding_separate_from_topology() -> Result<()> {
        let mut mesh = crate::primitives::uv_sphere(4, 4);
        mesh.indices.truncate(3);
        let template = ClusterTemplate::from_mesh(&mesh)?;
        assert_eq!(template.indices.len(), 4);
        assert_eq!(template.ranges[0].triangles, 1);
        Ok(())
    }

    #[test]
    fn joint_parts_preserve_triangle_indices_and_reject_deforming_seams() -> Result<()> {
        let mut mesh = crate::primitives::uv_sphere(4, 4);
        assert!(ClusterTemplate::rigid_parts(&mesh)?.is_none());
        mesh.indices = vec![3, 1, 0, 4, 5, 6, 0, 1, 2];
        mesh.joints = vec![[0, 0, 7, 0]; mesh.positions.len()];
        mesh.joints[4..].fill([0, 0, 3, 0]);
        mesh.weights = vec![[0., 0., 1., 0.]; mesh.positions.len()];
        let parts = ClusterTemplate::rigid_parts(&mesh)?.unwrap();
        assert_eq!(parts.len(), 2);
        for ((joint, t), (expected, triangles)) in parts
            .iter()
            .zip([(3, vec![4, 5, 6]), (7, vec![3, 1, 0, 0, 1, 2])])
        {
            assert_eq!(*joint, expected);
            assert_eq!(t.ranges.len(), 1);
            assert_eq!(t.ranges[0].triangles as usize * 3, triangles.len());
            assert!(
                t.indices
                    .iter()
                    .map(|&i| t.vertices[i as usize])
                    .take(triangles.len())
                    .eq(triangles)
            );
        }
        mesh.joints[0][2] = 3;
        assert!(ClusterTemplate::rigid_parts(&mesh)?.is_none());
        mesh.joints[0][2] = 7;
        for weights in [[0.1, 0., 0.9, 0.], [0.; 4]] {
            mesh.weights[0] = weights;
            assert!(ClusterTemplate::rigid_parts(&mesh)?.is_none());
        }
        mesh.weights[0] = [0., 0., 1., 0.];
        mesh.indices[1] = u32::MAX;
        assert!(ClusterTemplate::rigid_parts(&mesh)?.is_none());
        Ok(())
    }

    #[test]
    fn topology_partition_preserves_every_triangle() -> Result<()> {
        let mesh = crate::primitives::uv_sphere(45, 33);
        let t = ClusterTemplate::from_mesh(&mesh)?;
        assert!(t.ranges.len() > 1);
        let mut restored = vec![];
        for r in t.ranges {
            let start = r.first_index as usize;
            restored.extend(
                t.indices[start..start + r.triangles as usize * 3]
                    .iter()
                    .map(|&i| t.vertices[r.first_vertex as usize + i as usize]),
            );
        }
        assert_eq!(restored, mesh.indices);
        Ok(())
    }
}
