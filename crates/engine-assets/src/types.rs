use crate::registry::Asset;
use engine_core::AssetHandle;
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
    /// Asset is a traditional terrain heightfield chunk (rendered via traditional VS/FS + 16-bit prim_id).
    pub const TERRAIN_TRADITIONAL: Self = Self(1 << 2);
    /// Asset is an animated water surface / ribbon.
    pub const WATER: Self = Self(1 << 3);
    /// Asset is a low-poly HLOD proxy mesh (not re-baked into a multi-level DAG).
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
    pub(crate) fn has_skin_stream(&self) -> bool {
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
    /// - Upward terrain/mountain heightfield: non-skinned surface with >= 256 triangles (or
    ///   `TERRAIN_TRADITIONAL`) whose non-degenerate triangles all face strictly upward (`gn.y > 0`).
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

        for tri in self.indices.chunks_exact(3) {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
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
        if all_upward && (self.flags.contains(MeshFlags::TERRAIN_TRADITIONAL) || non_degen >= 256) {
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

/// Open material shading schema identifier.
/// IDs `0..16` are reserved for built-in schemas; IDs `>= 16` can be registered
/// dynamically via [`MaterialSchemaRegistry`] without editing `engine-assets`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ShadingModel(pub u16);

impl ShadingModel {
    pub const PBR: Self = Self(0);
    pub const TOON: Self = Self(1);
    pub const FOLIAGE: Self = Self(2);
    pub const WATER: Self = Self(3);
    pub const EMITTER: Self = Self(4);
    pub const TERRAIN: Self = Self(5);
    pub const FIRST_CUSTOM: u16 = 16;

    pub const fn id(self) -> u16 {
        self.0
    }

    pub const fn custom(offset: u16) -> Self {
        Self(Self::FIRST_CUSTOM.saturating_add(offset))
    }

    pub const fn builtin_name(self) -> Option<&'static str> {
        match self.0 {
            0 => Some("Pbr"),
            1 => Some("Toon"),
            2 => Some("Foliage"),
            3 => Some("Water"),
            4 => Some("Emitter"),
            5 => Some("Terrain"),
            _ => None,
        }
    }

    pub fn register_custom(name: &str) -> anyhow::Result<Self> {
        material_schema_registry().register(name)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        material_schema_registry().lookup(name)
    }

    pub fn name(self) -> String {
        if let Some(n) = self.builtin_name() {
            return n.to_owned();
        }
        material_schema_registry()
            .name_of(self)
            .unwrap_or_else(|| format!("Custom({})", self.0))
    }
}

impl std::fmt::Debug for ShadingModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name())
    }
}

impl Serialize for ShadingModel {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(name) = self.builtin_name() {
            serializer.serialize_str(name)
        } else if let Some(name) = material_schema_registry().name_of(*self) {
            serializer.serialize_str(&name)
        } else {
            serializer.serialize_u16(self.0)
        }
    }
}

impl<'de> Deserialize<'de> for ShadingModel {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Name(String),
            Id(u16),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Id(id) => Ok(Self(id)),
            Raw::Name(name) => {
                if let Some(found) = material_schema_registry().lookup(&name) {
                    Ok(found)
                } else {
                    material_schema_registry()
                        .register(&name)
                        .map_err(serde::de::Error::custom)
                }
            }
        }
    }
}

/// Thread-safe registry mapping material schema names to open [`ShadingModel`] IDs.
pub struct MaterialSchemaRegistry {
    inner: std::sync::RwLock<MaterialSchemaState>,
}

struct MaterialSchemaState {
    by_name: std::collections::HashMap<String, ShadingModel>,
    by_id: std::collections::HashMap<u16, String>,
    next_id: u16,
}

impl Default for MaterialSchemaRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MaterialSchemaRegistry {
    pub fn new() -> Self {
        let mut by_name = std::collections::HashMap::new();
        let mut by_id = std::collections::HashMap::new();
        for model in [
            ShadingModel::PBR,
            ShadingModel::TOON,
            ShadingModel::FOLIAGE,
            ShadingModel::WATER,
            ShadingModel::EMITTER,
            ShadingModel::TERRAIN,
        ] {
            let name = model.builtin_name().unwrap().to_owned();
            by_name.insert(name.clone(), model);
            by_name.insert(name.to_ascii_lowercase(), model);
            by_id.insert(model.0, name);
        }
        Self {
            inner: std::sync::RwLock::new(MaterialSchemaState {
                by_name,
                by_id,
                next_id: ShadingModel::FIRST_CUSTOM,
            }),
        }
    }

    pub fn register(&self, name: &str) -> anyhow::Result<ShadingModel> {
        anyhow::ensure!(
            !name.trim().is_empty(),
            "material schema name cannot be empty"
        );
        if let Some(&existing) = self.inner.read().unwrap().by_name.get(name) {
            return Ok(existing);
        }
        let mut state = self.inner.write().unwrap();
        if let Some(&existing) = state.by_name.get(name) {
            return Ok(existing);
        }
        anyhow::ensure!(
            state.next_id < u16::MAX,
            "material schema registry exhausted while registering '{name}'"
        );
        let id = state.next_id;
        state.next_id += 1;
        let model = ShadingModel(id);
        state.by_name.insert(name.to_owned(), model);
        state.by_id.insert(id, name.to_owned());
        Ok(model)
    }

    pub fn lookup(&self, name: &str) -> Option<ShadingModel> {
        let guard = self.inner.read().unwrap();
        guard
            .by_name
            .get(name)
            .or_else(|| guard.by_name.get(&name.to_ascii_lowercase()))
            .copied()
    }

    pub fn name_of(&self, model: ShadingModel) -> Option<String> {
        self.inner.read().unwrap().by_id.get(&model.0).cloned()
    }
}

pub fn material_schema_registry() -> &'static MaterialSchemaRegistry {
    static REGISTRY: std::sync::OnceLock<MaterialSchemaRegistry> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(MaterialSchemaRegistry::new)
}

/// Explicit, scene-agnostic per-material feature bitflags packed into `GpuMaterial.extra_slots.w`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterialFlags(pub u32);

impl MaterialFlags {
    pub const NONE: Self = Self(0);
    /// Two-sided geometry: flip geometric normal on backfaces for PBR/Toon; two-sided transmission for Foliage.
    pub const DOUBLE_SIDED: Self = Self(1 << 0);
    /// Receive generic world-space environmental top-coat deposition driven by `GpuWorldSurfaceParams`.
    pub const TOP_COAT: Self = Self(1 << 1);
    /// Procedural multi-part vertex-palette encoding `(ao, class)` in `uv.xy` (blends `vertex_palette_secondary` / `base_color` / `vertex_palette_tip`).
    pub const VERTEX_PALETTE: Self = Self(1 << 2);
    /// 4-layer world-space height/slope/strata triplanar terrain blending driven by `GpuWorldSurfaceParams`.
    pub const TRIPLANAR_LAYERS: Self = Self(1 << 3);
    /// Discrete 1D UV-index surface lookup table (`uv_lut_tex`: row 0 = sRGB albedo, row 1 = [_, roughness, metallic, _]).
    pub const UV_LUT: Self = Self(1 << 4);
    /// Set during encoding for a joint rigid coverage filter.
    pub const COVERAGE_PAIR: Self = Self(1 << 5);
    /// The uploaded parameter is a pre-evaluated base-color multiplier.
    pub const BASE_SCALE: Self = Self(1 << 6);
    /// Sample world-space Runtime Virtual Texture (RVT) Surface stack (BaseColor + Normal + Roughness)
    /// for O(1) terrain shading, grass-to-terrain fusion, or mesh-to-terrain contact blending.
    pub const RVT_SAMPLE_SURFACE: Self = Self(1 << 7);
    /// Sample world-space Runtime Virtual Texture (RVT) Height/Displacement stack (WorldHeight + CarvedDelta + CavityAO)
    /// for paged GPU vertex displacement, 4-tap finite-difference normals, and height-based contact blending.
    pub const RVT_SAMPLE_HEIGHT: Self = Self(1 << 8);
    /// Entity mesh renders top-down orthographically INTO active RVT physical tiles during `RvtBake`.
    pub const RVT_WRITER: Self = Self(1 << 9);
    /// Enables UE6-modeled Nanite Tessellation (Immediate Dice + 6-level recursive PatchSplit + PatchRasterize)
    /// and 2-iteration displaced barycentric resolve in `MaterialResolve`.
    pub const TESSELLATE_DISPLACE: Self = Self(1 << 10);
    /// Enables crack-free Phong / PN-Triangles curved surface smoothing during Nanite Tessellation.
    pub const TESSELLATE_PN: Self = Self(1 << 11);
    /// Enables texture or procedural heightmap micro-relief displacement during Nanite Tessellation.
    pub const TESSELLATE_HEIGHT_MAP: Self = Self(1 << 12);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl std::ops::BitOr for MaterialFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for MaterialFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Debug)]
pub struct MaterialAsset {
    /// Shared directional filter for a rigid detail/emitter pair. Does not change the mesh.
    pub coverage: Option<crate::CoverageProxy>,
    pub layers: crate::OpticalLayers,
    pub program: Option<std::sync::Arc<crate::SurfaceProgram>>,
    /// Instance parameters read by the graph's Parameter input.
    pub parameter: [f32; 4],
    pub name: String,
    pub shading: ShadingModel,
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    /// Direct linear HDR radiance (no implicit multiplier in shaders).
    pub emissive: [f32; 3],
    pub alpha_cutoff: f32,
    pub flags: MaterialFlags,
    /// Per-material scale on world top-coat deposition (`MaterialFlags::TOP_COAT`).
    pub coat_strength: f32,
    pub albedo_tex: Option<AssetHandle<TextureAsset>>,
    /// Generic width-dynamic 2-row discrete UV lookup table texture (`MaterialFlags::UV_LUT`).
    pub uv_lut_tex: Option<AssetHandle<TextureAsset>>,
    pub normal_tex: Option<AssetHandle<TextureAsset>>,
    pub orm_tex: Option<AssetHandle<TextureAsset>>,
    /// Extra triplanar terrain layer textures (`MaterialFlags::TRIPLANAR_LAYERS`):
    /// A = top-coat layer, B = steep strata/vein layer, C = flat ground layer.
    pub detail_tex_a: Option<AssetHandle<TextureAsset>>,
    pub detail_tex_b: Option<AssetHandle<TextureAsset>>,
    pub detail_tex_c: Option<AssetHandle<TextureAsset>>,
    /// Linear heightmap texture sampled during Nanite Tessellation (`MaterialFlags::TESSELLATE_HEIGHT_MAP`).
    pub displacement_tex: Option<AssetHandle<TextureAsset>>,
    /// Secondary linear color for `MaterialFlags::VERTEX_PALETTE` (e.g. wood/bark when `uv.y < 0.25`).
    pub vertex_palette_secondary: [f32; 3],
    /// Tip/highlight linear color for `MaterialFlags::VERTEX_PALETTE` (`uv.y -> 1.0`).
    pub vertex_palette_tip: [f32; 3],
    /// Tip color blend weight (`0..1`) for `MaterialFlags::VERTEX_PALETTE`.
    pub vertex_palette_tip_blend: f32,
    /// Low-frequency world-space color variation amplitude for `MaterialFlags::VERTEX_PALETTE`.
    pub vertex_palette_variation: f32,
    /// Water foam albedo (`ShadingModel::Water`).
    pub water_foam_color: [f32; 3],
    /// Water foam blend strength (`ShadingModel::Water`).
    pub water_foam_strength: f32,
    /// Generic water wave & flow parameters (`ShadingModel::Water`):
    /// `[wave_speed, world_wave_amp, uv_flow_speed, uv_disp_amp]`.
    pub water_wave_params: [f32; 4],
    /// Conservative NDAG displacement bounds, in world meters and mesh units respectively.
    pub max_world_offset: f32,
    pub max_local_displacement: f32,
    /// Neutral height center in `[0..1]` for texture heightmap displacement (`0.5` = signed around mid-gray).
    pub displacement_center: f32,
    /// Projected pixel size threshold at which Nanite Tessellation fades out (`0.0` = no distance fade).
    pub displacement_fade_px: f32,
    /// Phong / PN-Triangles surface curvature smoothing factor in `[0..1]` (`MaterialFlags::TESSELLATE_PN`).
    pub tessellation_pn_strength: f32,
    /// UV tiling multiplier / uniform density scale for displacement heightmap sampling.
    pub displacement_uv_scale: f32,
    /// Target pixels per diced micro-triangle edge (UE6 default `2.0` px -> `InvDiceRate = 0.5`).
    pub tessellation_dice_rate: f32,
}

impl Default for MaterialAsset {
    fn default() -> Self {
        Self {
            name: "DefaultMaterial".into(),
            coverage: None,
            layers: Default::default(),
            program: None,
            parameter: [1.; 4],
            shading: ShadingModel::PBR,
            base_color: [0.8, 0.8, 0.8, 1.0],
            metallic: 0.0,
            roughness: 0.5,
            emissive: [0.0; 3],
            alpha_cutoff: 0.0,
            flags: MaterialFlags::NONE,
            coat_strength: 1.0,
            albedo_tex: None,
            uv_lut_tex: None,
            normal_tex: None,
            orm_tex: None,
            detail_tex_a: None,
            detail_tex_b: None,
            detail_tex_c: None,
            displacement_tex: None,
            vertex_palette_secondary: [0.15, 0.10, 0.065],
            vertex_palette_tip: [0.55, 0.63, 0.71],
            vertex_palette_tip_blend: 0.0,
            vertex_palette_variation: 0.0,
            water_foam_color: [0.75, 0.85, 0.90],
            water_foam_strength: 0.35,
            water_wave_params: [1.0, 0.0, 0.0, 0.0],
            max_world_offset: 0.,
            max_local_displacement: 0.,
            displacement_center: 0.5,
            displacement_fade_px: 0.0,
            tessellation_pn_strength: 0.65,
            displacement_uv_scale: 1.0,
            tessellation_dice_rate: 2.0,
        }
    }
}

impl Asset for MaterialAsset {
    const TYPE_NAME: &'static str = "MaterialAsset";
}

/// 128-byte scene-agnostic per-frame World Surface Parameter Collection (`GpuWorldSurfaceParams`).
/// Double-buffered per frame-in-flight slot in `DynamicFrameBuffers` (zero Frame N-1 overwrite race!).
/// Drives generic 4-layer triplanar terrain blending, world-space top-coat deposition, global wetness,
/// SVT residency mip bias, and frame `dt` with zero scene-specific constants in shaders.
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct GpuWorldSurfaceParams {
    /// x: base_triplanar_scale, y: ground_triplanar_scale, z: coat_triplanar_scale, w: strata_triplanar_scale
    pub triplanar_scales: [f32; 4],
    /// x: coat_alt_min, y: coat_alt_max, z: coat_coverage (0 = disabled), w: base_normal_strength
    pub coat_altitude: [f32; 4],
    /// rgb: coat_tint, w: coat_roughness
    pub coat_tint_rough: [f32; 4],
    /// rgb: strata_tint, w: strata_strength (0 = disabled)
    pub strata_tint_strength: [f32; 4],
    /// x: strata_alt_min, y: strata_alt_max, z: strata_slope_min, w: strata_slope_max
    pub strata_mask_params: [f32; 4],
    /// x: ground_alt_fade_start, y: ground_alt_fade_end, z: ground_slope_min, w: ground_slope_max
    pub ground_mask_params: [f32; 4],
    /// rgb: ground_tint, w: prop_coat_alt_min
    pub ground_tint_prop_alt: [f32; 4],
    /// x: global_wetness (0..1), y: prop_coat_alt_max, z: svt_residency_mip_bias, w: delta_time_s
    pub weather_and_globals: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuWorldSurfaceParams>() == 128);

impl Default for GpuWorldSurfaceParams {
    fn default() -> Self {
        Self {
            triplanar_scales: [0.06, 0.08, 0.07, 0.05],
            coat_altitude: [0.0, 100.0, 0.0, 1.0],
            coat_tint_rough: [0.90, 0.90, 0.90, 0.45],
            strata_tint_strength: [1.0, 1.0, 1.0, 0.0],
            strata_mask_params: [0.0, 100.0, 0.50, 0.85],
            ground_mask_params: [100.0, 200.0, 0.65, 0.88],
            ground_tint_prop_alt: [1.0, 1.0, 1.0, 0.0],
            weather_and_globals: [0.0, 50.0, 0.0, 1.0 / 60.0],
        }
    }
}

#[derive(Clone, Debug)]
pub struct TextureAsset {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub srgb: bool,
    pub rgba8: Vec<u8>,
    crc32_cache: std::sync::OnceLock<u32>,
}

impl TextureAsset {
    pub fn new(
        name: impl Into<String>,
        width: u32,
        height: u32,
        srgb: bool,
        rgba8: Vec<u8>,
    ) -> Self {
        Self {
            name: name.into(),
            width,
            height,
            srgb,
            rgba8,
            crc32_cache: std::sync::OnceLock::new(),
        }
    }

    /// Lazily computes and caches the CRC32 fingerprint of `rgba8` so repeated
    /// `BakeSurface` fingerprints sharing the same texture incur O(1) cost.
    #[inline]
    pub fn crc32(&self) -> u32 {
        *self.crc32_cache.get_or_init(|| crate::crc32(&self.rgba8))
    }

    /// Clears the cached CRC32 after in-place mutation of `rgba8`.
    #[inline]
    pub fn invalidate_crc32(&mut self) {
        self.crc32_cache.take();
    }
}

impl Asset for TextureAsset {
    const TYPE_NAME: &'static str = "TextureAsset";
}

#[cfg(test)]
mod backface_cull_tests {
    use super::*;

    fn unit_cube(flip: bool) -> MeshAsset {
        let positions = vec![
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ];
        let mut indices = vec![
            4, 5, 6, 4, 6, 7, // +Z
            1, 0, 3, 1, 3, 2, // -Z
            0, 4, 7, 0, 7, 3, // -X
            5, 1, 2, 5, 2, 6, // +X
            3, 7, 6, 3, 6, 2, // +Y
            0, 1, 5, 0, 5, 4, // -Y
        ];
        if flip {
            for tri in indices.chunks_exact_mut(3) {
                tri.swap(1, 2);
            }
        }
        MeshAsset {
            bake_surface: None,
            name: "cube".into(),
            positions,
            normals: vec![],
            uvs: vec![],
            joints: vec![],
            weights: vec![],
            indices,
            bounds_center: [0.0; 3],
            bounds_radius: 2.0,
            flags: MeshFlags::NONE,
        }
    }

    #[test]
    fn closed_outward_manifold_is_cullable_while_inverted_and_open_shells_are_not() {
        assert!(unit_cube(false).is_backface_cullable());
        assert!(!unit_cube(true).is_backface_cullable());

        // Removing one face turns the cube into an open shell -> must NOT be backface culled.
        let mut open = unit_cube(false);
        open.indices.truncate(open.indices.len() - 6);
        assert!(!open.is_backface_cullable());

        // Traditional upward terrain heightfield -> safely backface cullable from above.
        let terrain = MeshAsset {
            bake_surface: None,
            name: "terrain".into(),
            positions: vec![
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
            ],
            normals: vec![],
            uvs: vec![],
            joints: vec![],
            weights: vec![],
            indices: vec![0, 1, 2, 0, 2, 3],
            bounds_center: [0.5, 0.0, 0.5],
            bounds_radius: 1.0,
            flags: MeshFlags::TERRAIN_TRADITIONAL,
        };
        assert!(terrain.is_backface_cullable());
    }

    #[test]
    fn cold_cpu_geometry_release_preserves_bounds_and_cullability_without_bumping_revision() {
        let reg = crate::AssetRegistry::new();
        let mut cube = unit_cube(false);
        cube.compute_bounds();
        cube.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
        let handle = reg.insert_named("static_cube", cube.clone());
        let rev_before = reg.revision();
        let mesh_rev_before = reg.type_revision::<MeshAsset>();

        let freed = reg.release_mesh_cpu_geometry(handle.id);
        assert!(freed > 0);
        assert_eq!(reg.revision(), rev_before);
        assert_eq!(reg.type_revision::<MeshAsset>(), mesh_rev_before);

        let compacted = reg.get(handle).unwrap();
        assert!(compacted.is_cpu_geometry_released());
        assert!(compacted.positions.is_empty() && compacted.indices.is_empty());
        assert_eq!(compacted.bounds_center, cube.bounds_center);
        assert_eq!(compacted.bounds_radius, cube.bounds_radius);
        assert!(compacted.is_backface_cullable());
        // Second call is an idempotent no-op.
        assert_eq!(reg.release_mesh_cpu_geometry(handle.id), 0);

        // Skinned meshes and default Keep meshes must never be compacted.
        let mut skinned = unit_cube(false);
        skinned.joints = vec![[0, 0, 0, 0]; skinned.positions.len()];
        skinned.weights = vec![[1.0, 0.0, 0.0, 0.0]; skinned.positions.len()];
        skinned.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
        assert_eq!(skinned.cpu_retention(), MeshCpuRetention::Keep);
        let sh = reg.insert_named("skinned_cube", skinned);
        assert_eq!(reg.release_mesh_cpu_geometry(sh.id), 0);
    }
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

/// Slim 24-byte GPU static vertex matching `VertexData` in `shaders/common.slang`.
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
