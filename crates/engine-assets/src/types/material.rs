use super::TextureAsset;
use crate::registry::Asset;
use engine_core::AssetHandle;
use serde::{Deserialize, Serialize};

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
    pub coverage: Option<Box<crate::CoverageProxy>>,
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

/// Per-frame World Surface Parameter Collection (`GpuWorldSurfaceParams`).
/// Each frame slot has its own copy. Supports 4-layer triplanar terrain, dry palette
/// grading, top-coat deposition, wetness, SVT residency mip bias and render time step.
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
    /// Linear RGB transform of the dry, weather-responsive RVT palette, before top coat.
    pub palette_r: [f32; 3],
    pub palette_g: [f32; 3],
    pub palette_b: [f32; 3],
    /// Blend from the authored colors to the transformed palette. Zero disables grading.
    pub palette_weight: f32,
}
const _: () =
    assert!(std::mem::size_of::<GpuWorldSurfaceParams>() == engine_gpu_abi::WORLD_SURFACE_BYTES);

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
            palette_r: [1.0, 0.0, 0.0],
            palette_g: [0.0, 1.0, 0.0],
            palette_b: [0.0, 0.0, 1.0],
            palette_weight: 0.0,
        }
    }
}
