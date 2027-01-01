use crate::registry::Asset;
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};

/// Explicit asset-level geometry classification flags (single source of truth — zero string heuristics!).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshFlags(pub u32);

impl MeshFlags {
    pub const NONE: Self = Self(0);
    /// Asset should be baked/streamed through the Unified Cluster DAG + 8-Way BVH + Mesh Shader pipeline.
    pub const DAG_ELIGIBLE: Self = Self(1 << 0);
    /// Asset's coarse DAG levels transition into SGGX `4×4×4` Voxel Clusters (`ShapePreservation::Voxelize`).
    pub const ALLOW_VOXEL_FALLBACK: Self = Self(1 << 1);
    /// Asset is an animated water surface / ribbon.
    pub const WATER: Self = Self(1 << 3);
    /// Asset is a distant HLOD proxy mesh (paired with `DAG_ELIGIBLE` for unified Cluster-LOD + MegaGeometry CLAS).
    pub const PROXY_HLOD: Self = Self(1 << 4);
    /// Asset encodes `(ao, surface_class)` in `uv.xy` (read directly by voxelizer instead of heuristic height AO).
    pub const UV_BAKED_VERTEX_ATTRS: Self = Self(1 << 5);
    /// Retain lightweight base vertex/index GPU buffers alongside the paged NDAG stream
    /// (used by NDAG meshes that also rasterize top-down into Runtime Virtual Textures).
    pub const RETAIN_BASE_BUFFERS: Self = Self(1 << 6);
    /// Opt-in policy: static non-skinned CPU geometry arrays (`positions`, `normals`, `uvs`,
    /// `indices`) may be compacted and freed after GPU + RayScene upload completes.
    pub const RELEASE_CPU_AFTER_UPLOAD: Self = Self(1 << 7);
    /// Set once cold CPU vertex/index buffers have been compacted after GPU upload.
    pub const CPU_GEOMETRY_RELEASED: Self = Self(1 << 8);
    /// Cached `is_backface_cullable()` verdict preserved across cold CPU geometry release.
    pub const BACKFACE_CULLABLE_HINT: Self = Self(1 << 9);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl std::ops::BitOr for MeshFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for MeshFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// CPU-side geometry retention policy for static [`MeshAsset`] payloads after GPU upload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeshCpuRetention {
    /// Retain CPU vertex/index arrays resident (required for skinned meshes, runtime HLOD
    /// aggregation, RVT base buffers, or CPU-side inspection).
    #[default]
    Keep,
    /// Eligible to drop cold CPU vertex/index arrays once GPU + RayScene upload completes,
    /// preserving bounds, flags, and cached backface-cullability metadata.
    ReleaseAfterGpuUpload,
}

/// Triangle mesh asset supporting static meshes, skinned meshes, and Unified Tri+Voxel DAG assets.
#[derive(Clone, Debug)]
pub struct MeshAsset {
    /// Source for voxel shading, alpha coverage and static proxy quality checks.
    pub bake_surface: Option<std::sync::Arc<crate::BakeSurface>>,
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,
    pub flags: MeshFlags,
}

impl Asset for MeshAsset {
    const TYPE_NAME: &'static str = "MeshAsset";
}

impl MeshAsset {
    /// Every vertex has a joint and weight record. This checks the stream
    /// lengths only. Consumers still validate weight values and palette indices.
    pub fn has_skin_stream(&self) -> bool {
        !self.joints.is_empty()
            && self.joints.len() == self.positions.len()
            && self.weights.len() == self.positions.len()
    }

    /// Effective CPU geometry retention policy for this mesh.
    /// Skinned meshes and `RETAIN_BASE_BUFFERS` meshes always report [`MeshCpuRetention::Keep`].
    #[inline]
    pub fn cpu_retention(&self) -> MeshCpuRetention {
        if self.flags.contains(MeshFlags::RELEASE_CPU_AFTER_UPLOAD)
            && !self.has_skin_stream()
            && !self.flags.contains(MeshFlags::RETAIN_BASE_BUFFERS)
        {
            MeshCpuRetention::ReleaseAfterGpuUpload
        } else {
            MeshCpuRetention::Keep
        }
    }

    /// Opt this mesh into or out of post-upload cold CPU geometry compaction.
    #[inline]
    pub fn set_cpu_retention(&mut self, retention: MeshCpuRetention) {
        match retention {
            MeshCpuRetention::Keep => {
                self.flags.0 &= !MeshFlags::RELEASE_CPU_AFTER_UPLOAD.0;
            }
            MeshCpuRetention::ReleaseAfterGpuUpload => {
                self.flags |= MeshFlags::RELEASE_CPU_AFTER_UPLOAD;
            }
        }
    }

    /// True if cold CPU vertex/index buffers have already been released.
    #[inline]
    pub fn is_cpu_geometry_released(&self) -> bool {
        self.flags.contains(MeshFlags::CPU_GEOMETRY_RELEASED)
    }

    /// Approximate heap bytes currently held by CPU geometry arrays.
    pub fn cpu_geometry_bytes(&self) -> usize {
        self.positions.capacity() * std::mem::size_of::<[f32; 3]>()
            + self.normals.capacity() * std::mem::size_of::<[f32; 3]>()
            + self.uvs.capacity() * std::mem::size_of::<[f32; 2]>()
            + self.joints.capacity() * std::mem::size_of::<[u16; 4]>()
            + self.weights.capacity() * std::mem::size_of::<[f32; 4]>()
            + self.indices.capacity() * std::mem::size_of::<u32>()
    }

    /// Produce a cold metadata-only clone with CPU vertex/index buffers freed if eligible,
    /// preserving `bounds_center`, `bounds_radius`, `flags`, `bake_surface`, and `is_backface_cullable()`.
    pub fn compacted_without_cpu_geometry(&self) -> Option<(Self, usize)> {
        if self.cpu_retention() != MeshCpuRetention::ReleaseAfterGpuUpload
            || self.is_cpu_geometry_released()
            || (self.positions.is_empty() && self.indices.is_empty())
        {
            return None;
        }
        let cullable = self.is_backface_cullable();
        let freed = self.cpu_geometry_bytes();
        let mut flags = self.flags | MeshFlags::CPU_GEOMETRY_RELEASED;
        if cullable {
            flags |= MeshFlags::BACKFACE_CULLABLE_HINT;
        } else {
            flags.0 &= !MeshFlags::BACKFACE_CULLABLE_HINT.0;
        }
        Some((
            Self {
                bake_surface: self.bake_surface.clone(),
                name: self.name.clone(),
                positions: Vec::new(),
                normals: Vec::new(),
                uvs: Vec::new(),
                joints: Vec::new(),
                weights: Vec::new(),
                indices: Vec::new(),
                bounds_center: self.bounds_center,
                bounds_radius: self.bounds_radius,
                flags,
            },
            freed,
        ))
    }

    pub(crate) fn packed_vertex(&self, i: usize) -> GpuVertex {
        GpuVertex {
            pos: self.positions[i],
            oct_normal: pack_oct_normal_snorm16x2(
                self.normals.get(i).copied().unwrap_or([0., 1., 0.]),
            ),
            uv: self.uvs.get(i).copied().unwrap_or_default(),
        }
    }

    pub fn compute_bounds(&mut self) {
        if self.positions.is_empty() {
            self.bounds_center = [0.0; 3];
            self.bounds_radius = 0.0;
            return;
        }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for &p in &self.positions {
            let v = Vec3::from_array(p);
            min = min.min(v);
            max = max.max(v);
        }
        let center = (min + max) * 0.5;
        let mut r2 = 0.0f32;
        for &p in &self.positions {
            r2 = r2.max(Vec3::from_array(p).distance_squared(center));
        }
        self.bounds_center = center.to_array();
        self.bounds_radius = r2.sqrt();
    }

    /// Geometrically verifies whether this mesh is guaranteed safe for single-sided
    /// backface culling (`CullMode::Back`) with zero visual loss:
    /// - Closed outward 2-manifold: welding vertices on a 1 mm grid yields zero unmatched
    ///   boundary half-edges and strictly positive signed volume (`V > 0`), so backfaces are
    ///   mathematically invisible from outside the shell.
    /// - Upward terrain/mountain heightfield: non-skinned surface with >= 256 triangles
    ///   whose non-degenerate triangles all face strictly upward (`gn.y > 0`).
    ///
    /// Open thin shells (petals, curtains, awnings, hollow hulls) and inside-out meshes return `false`.
    pub fn is_backface_cullable(&self) -> bool {
        if self.flags.contains(MeshFlags::CPU_GEOMETRY_RELEASED) {
            return self.flags.contains(MeshFlags::BACKFACE_CULLABLE_HINT);
        }
        let vcount = self.positions.len();
        if vcount == 0 || self.indices.len() < 3 {
            return false;
        }
        // 1. Fast cache-friendly vertex weld on a 1 mm quantized grid via sort (zero SipHash).
        let mut pts: Vec<([i32; 3], u32)> = Vec::with_capacity(vcount);
        for (i, &[x, y, z]) in self.positions.iter().enumerate() {
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return false;
            }
            pts.push((
                [
                    (x * 1000.0).round() as i32,
                    (y * 1000.0).round() as i32,
                    (z * 1000.0).round() as i32,
                ],
                i as u32,
            ));
        }
        pts.sort_unstable_by_key(|p| p.0);
        let mut remap = vec![0u32; vcount];
        let mut unique_id = 0u32;
        for (k, &(key, orig)) in pts.iter().enumerate() {
            if k > 0 && key != pts[k - 1].0 {
                unique_id += 1;
            }
            remap[orig as usize] = unique_id;
        }
        if unique_id >= (1u32 << 31) {
            return false;
        }

        // 2. Accumulate signed volume, upward check, and directed half-edges `(lo, hi, dir)`.
        let mut edges: Vec<u64> = Vec::with_capacity(self.indices.len());
        let mut vol6 = 0.0f64;
        let mut all_upward = !self.has_skin_stream();
        let mut non_degen = 0usize;

        for &tri in self.indices.as_chunks::<3>().0 {
            let [i0, i1, i2] = tri.map(|i| i as usize);
            if i0 >= vcount || i1 >= vcount || i2 >= vcount {
                return false;
            }
            let (a, b, c) = (remap[i0], remap[i1], remap[i2]);
            if a == b || b == c || c == a {
                continue;
            }
            non_degen += 1;
            let p0 = glam::DVec3::from_array(self.positions[i0].map(f64::from));
            let p1 = glam::DVec3::from_array(self.positions[i1].map(f64::from));
            let p2 = glam::DVec3::from_array(self.positions[i2].map(f64::from));
            vol6 += p0.dot(p1.cross(p2));
            if all_upward && (p1 - p0).cross(p2 - p0).y <= 0.0 {
                all_upward = false;
            }
            for (u, v) in [(a, b), (b, c), (c, a)] {
                let (lo, hi, rev) = if u < v { (u, v, 0u64) } else { (v, u, 1u64) };
                edges.push(((lo as u64) << 33) | ((hi as u64) << 1) | rev);
            }
        }
        if non_degen == 0 {
            return false;
        }
        if all_upward && non_degen >= 256 {
            return true;
        }
        if vol6 <= 1e-6 {
            return false;
        }
        // Closed consistent 2-manifold iff every undirected edge has equal forward and reverse counts.
        edges.sort_unstable();
        let mut i = 0;
        while i < edges.len() {
            let key = edges[i] >> 1;
            let mut bal = 0i32;
            while i < edges.len() && (edges[i] >> 1) == key {
                bal += if (edges[i] & 1) == 0 { 1 } else { -1 };
                i += 1;
            }
            if bal != 0 {
                return false;
            }
        }
        true
    }
}

/// Rigged skeleton asset (loaded from glTF skin or SOMA rig).
#[derive(Clone, Debug)]
pub struct SkeletonAsset {
    pub name: String,
    pub joint_names: Vec<String>,
    pub parents: Vec<Option<u16>>,
    pub inverse_bind_matrices: Vec<Mat4>,
    pub bind_local_transforms: Vec<Mat4>,
}

impl Asset for SkeletonAsset {
    const TYPE_NAME: &'static str = "SkeletonAsset";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ColliderShape {
    Box {
        half_extents: [f32; 3],
    },
    Sphere {
        radius: f32,
    },
    CapsuleY {
        half_height: f32,
        radius: f32,
    },
    ConvexHull {
        points: Vec<[f32; 3]>,
    },
    TriMesh {
        vertices: Vec<[f32; 3]>,
        indices: Vec<[u32; 3]>,
    },
    HeightField {
        nrows: usize,
        ncols: usize,
        heights: Vec<f32>,
        scale: [f32; 3],
    },
    Compound {
        parts: Vec<([f32; 3], [f32; 4], Box<ColliderShape>)>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhysicsProxyAsset {
    pub name: String,
    pub shape: ColliderShape,
    pub mass: f32,
    pub friction: f32,
    pub restitution: f32,
}

impl Asset for PhysicsProxyAsset {
    const TYPE_NAME: &'static str = "PhysicsProxyAsset";
}

/// Slim 24-byte GPU static vertex matching `VertexData` in `shaders/core/common.slang`.
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct GpuVertex {
    pub pos: [f32; 3],
    pub oct_normal: u32,
    pub uv: [f32; 2],
}
const _: () = assert!(std::mem::size_of::<GpuVertex>() == 24);

/// Optional 8-byte GPU skinning side-stream allocated ONLY for skinned meshes (`GpuSkinVertex`).
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct GpuSkinVertex {
    pub joints_u8x4: u32,
    pub weights_u8x4: u32,
}
const _: () = assert!(std::mem::size_of::<GpuSkinVertex>() == 8);

#[inline]
pub fn pack_oct_normal_snorm16x2(n: [f32; 3]) -> u32 {
    let v = Vec3::from_array(n).normalize_or(Vec3::Y);
    let l1 = (v.x.abs() + v.y.abs() + v.z.abs()).max(1e-6);
    let mut ox = v.x / l1;
    let mut oy = v.y / l1;
    if v.z < 0.0 {
        let sx = if ox >= 0.0 { 1.0 } else { -1.0 };
        let sy = if oy >= 0.0 { 1.0 } else { -1.0 };
        let nx = (1.0 - oy.abs()) * sx;
        let ny = (1.0 - ox.abs()) * sy;
        ox = nx;
        oy = ny;
    }
    let ix = (ox.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    let iy = (oy.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    (ix as u16 as u32) | ((iy as u16 as u32) << 16)
}

#[inline]
pub fn unpack_oct_normal_snorm16x2(packed: u32) -> [f32; 3] {
    let ix = (packed & 0xFFFF) as i16;
    let iy = (packed >> 16) as i16;
    let ox = (ix as f32 / 32767.0).clamp(-1.0, 1.0);
    let oy = (iy as f32 / 32767.0).clamp(-1.0, 1.0);
    let mut z = 1.0 - ox.abs() - oy.abs();
    let (mut x, mut y) = (ox, oy);
    if z < 0.0 {
        let sx = if x >= 0.0 { 1.0 } else { -1.0 };
        let sy = if y >= 0.0 { 1.0 } else { -1.0 };
        let nx = (1.0 - y.abs()) * sx;
        let ny = (1.0 - x.abs()) * sy;
        x = nx;
        y = ny;
        z = -z;
    }
    Vec3::new(x, y, z).normalize_or(Vec3::Y).to_array()
}

#[inline]
pub fn pack_skin_vertex(joints: [u16; 4], weights: [f32; 4]) -> GpuSkinVertex {
    let j = joints.map(|v| v.min(255) as u8);
    let w = if weights.iter().map(|w| w.max(0.0)).sum::<f32>() > 1e-5 {
        crate::sggx::quantize_weights_u8(&weights)
    } else {
        [0; 4]
    };
    GpuSkinVertex {
        joints_u8x4: u32::from_le_bytes(j),
        weights_u8x4: u32::from_le_bytes(w),
    }
}
