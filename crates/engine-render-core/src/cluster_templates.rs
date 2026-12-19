//! Portable, versioned topology. Driver-specific NV templates are compiled
//! from these ranges on the GPU and never serialized across drivers.
use anyhow::{Context, Result, ensure};
use engine_assets::MeshAsset;
use engine_assets::crc32;
use engine_rhi_vulkan::mega::{ClusterRange, GeometryInput};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

const MAGIC: u32 = u32::from_le_bytes(*b"RT01");
const LIMIT: usize = 128;
pub struct ClusterTemplate {
    ranges: Vec<ClusterRange>,
    pub(crate) vertices: Vec<u32>,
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
        // A stamp avoids clearing a mesh-sized map between clusters.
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

    fn decode(bytes: &[u8], mesh: &MeshAsset, source: &[u32]) -> Option<Self> {
        let header = bytemuck::pod_read_unaligned::<[u32; 4]>(bytes.get(..16)?);
        let payload = &bytes[16..];
        if header[0] != MAGIC || header[1] != crc32(payload) {
            return None;
        }
        let end = header[2] as usize * size_of::<ClusterRange>();
        let vi = end + header[3] as usize * 4;
        let ranges: Vec<ClusterRange> = payload
            .get(..end)?
            .chunks_exact(size_of::<ClusterRange>())
            .map(bytemuck::pod_read_unaligned)
            .collect();
        let vertices: Vec<u32> = payload
            .get(end..vi)?
            .chunks_exact(4)
            .map(bytemuck::pod_read_unaligned)
            .collect();
        let indices = payload.get(vi..)?.to_vec();
        // GPU index ranges are four-byte aligned. The source triangle
        // count excludes the padding between consecutive ranges.
        let mut index_cursor = 0;
        let mut total = 0;
        let mut vertex_total = 0;
        for r in &ranges {
            if r.first_vertex as usize != vertex_total
                || r.first_index as usize != index_cursor
                || r.vertices as usize > LIMIT
                || r.triangles as usize > LIMIT
                || r.vertices == 0
                || r.triangles == 0
            {
                return None;
            }
            let start = r.first_index as usize;
            let n = r.triangles as usize * 3;
            if r.first_vertex as usize + r.vertices as usize > vertices.len()
                || indices
                    .get(start..start + n)?
                    .iter()
                    .any(|&i| u32::from(i) >= r.vertices)
            {
                return None;
            }
            index_cursor = (start + n).next_multiple_of(4);
            total += n;
            vertex_total += r.vertices as usize;
        }
        if vertex_total != vertices.len()
            || index_cursor != indices.len()
            || total != source.len()
            || vertices.iter().any(|&v| v as usize >= mesh.positions.len())
        {
            return None;
        }
        Some(Self {
            ranges,
            vertices,
            indices,
        })
    }
    fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![0u8; 16];
        bytes.extend_from_slice(bytemuck::cast_slice(&self.ranges));
        bytes.extend_from_slice(bytemuck::cast_slice(&self.vertices));
        bytes.extend_from_slice(&self.indices);
        let header = [
            MAGIC,
            crc32(&bytes[16..]),
            self.ranges.len() as u32,
            self.vertices.len() as u32,
        ];
        bytes[..16].copy_from_slice(bytemuck::bytes_of(&header));
        bytes
    }
    pub fn load(mesh: &MeshAsset, dir: Option<&Path>) -> Result<Self> {
        Self::from_triangles(mesh, &mesh.indices, dir)
    }

    /// An articulated shell can instance bind-space BLASes if and only if
    /// *every* triangle moves as a unit. A single seam joining two joints
    /// sends the whole primitive down the ordinary deformation path.
    pub fn rigid_parts(mesh: &MeshAsset, dir: Option<&Path>) -> Result<Option<Vec<(u32, Self)>>> {
        if mesh.joints.len() != mesh.positions.len()
            || mesh.weights.len() != mesh.positions.len()
            || mesh.indices.is_empty()
            || !mesh.indices.len().is_multiple_of(3)
        {
            return Ok(None);
        }
        let mut bones = Vec::with_capacity(mesh.positions.len());
        for (&joints, &weights) in mesh.joints.iter().zip(&mesh.weights) {
            let packed = engine_assets::pack_skin_vertex(joints, weights);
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
            templates.push((bone, Self::from_triangles(mesh, &indices, dir)?));
        }
        Ok(Some(templates))
    }

    fn from_triangles(mesh: &MeshAsset, source: &[u32], dir: Option<&Path>) -> Result<Self> {
        let Some(root) = dir else {
            return Self::partition(mesh, source);
        };
        let mut hash = DefaultHasher::new();
        MAGIC.hash(&mut hash);
        mesh.positions.len().hash(&mut hash);
        source.hash(&mut hash);
        let path = root.join(format!("{:016x}.rtpl", hash.finish()));
        if let Ok(bytes) = std::fs::read(&path)
            && let Some(cache) = Self::decode(&bytes, mesh, source)
        {
            return Ok(cache);
        }
        let data = Self::partition(mesh, source)?;
        std::fs::create_dir_all(root)?;
        std::fs::write(&path, data.encode())?;
        Ok(data)
    }
    pub(crate) fn ranges(&self) -> &[ClusterRange] {
        &self.ranges
    }
    pub(crate) fn indices(&self) -> &[u8] {
        &self.indices
    }
    pub(crate) fn append(&self, mesh: &MeshAsset, data: &mut GeometryInput) {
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
        let mut mesh = engine_assets::primitives::uv_sphere(4, 4);
        mesh.indices.truncate(3);
        let encoded = ClusterTemplate::partition(&mesh, &mesh.indices)?.encode();
        let template = ClusterTemplate::decode(&encoded, &mesh, &mesh.indices).unwrap();
        assert_eq!(template.indices.len(), 4);
        assert_eq!(template.ranges[0].triangles, 1);
        let mut forged = template;
        forged.ranges[0].first_index = 1;
        assert!(ClusterTemplate::decode(&forged.encode(), &mesh, &mesh.indices).is_none());
        Ok(())
    }
    #[test]
    fn joint_parts_preserve_triangle_indices_and_reject_deforming_seams() -> Result<()> {
        let mut mesh = engine_assets::primitives::uv_sphere(4, 4);
        assert!(ClusterTemplate::rigid_parts(&mesh, None)?.is_none());
        mesh.indices = vec![3, 1, 0, 4, 5, 6, 0, 1, 2];
        mesh.joints = vec![[0, 0, 7, 0]; mesh.positions.len()];
        mesh.joints[4..].fill([0, 0, 3, 0]);
        mesh.weights = vec![[0., 0., 1., 0.]; mesh.positions.len()];
        let parts = ClusterTemplate::rigid_parts(&mesh, None)?.unwrap();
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
        assert!(ClusterTemplate::rigid_parts(&mesh, None)?.is_none());
        mesh.joints[0][2] = 7;
        for weights in [[0.1, 0., 0.9, 0.], [0.; 4]] {
            mesh.weights[0] = weights;
            assert!(ClusterTemplate::rigid_parts(&mesh, None)?.is_none());
        }
        mesh.weights[0] = [0., 0., 1., 0.];
        mesh.indices[1] = u32::MAX;
        assert!(ClusterTemplate::rigid_parts(&mesh, None)?.is_none());
        Ok(())
    }

    #[test]
    fn topology_roundtrip_and_corruption() -> Result<()> {
        let mesh = engine_assets::primitives::uv_sphere(45, 33);
        let mut bytes = ClusterTemplate::partition(&mesh, &mesh.indices)?.encode();
        let t = ClusterTemplate::decode(&bytes, &mesh, &mesh.indices).unwrap();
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
        bytes[21] ^= 7;
        assert!(ClusterTemplate::decode(&bytes, &mesh, &mesh.indices).is_none());
        Ok(())
    }
}
