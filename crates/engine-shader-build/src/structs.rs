//! Single-source-of-truth Rust <-> Slang GPU struct ABI schema.
//!
//! For each of the engine, VFX and HUD tables, generate both the Slang declarations
//! and Rust field-offset / size assertions. Checks are compiled in the owning crate.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy)]
enum FieldType {
    F32,
    U32,
    U64,
    Float2,
    Float3,
    Float4,
    Int3,
    Uint4,
    Float4x4,
    Array {
        elem: &'static str,
        count_expr: &'static str,
        count_val: usize,
        elem_size: usize,
        elem_align: usize,
    },
    Struct {
        slang: &'static str,
        size: usize,
        align: usize,
    },
}

impl FieldType {
    const fn size(self) -> usize {
        match self {
            Self::F32 | Self::U32 => 4,
            Self::U64 | Self::Float2 => 8,
            Self::Float3 | Self::Int3 => 12,
            Self::Float4 | Self::Uint4 => 16,
            Self::Float4x4 => 64,
            Self::Array {
                count_val,
                elem_size,
                ..
            } => count_val * elem_size,
            Self::Struct { size, .. } => size,
        }
    }

    const fn align(self) -> usize {
        match self {
            Self::F32
            | Self::U32
            | Self::Float2
            | Self::Float3
            | Self::Float4
            | Self::Int3
            | Self::Uint4
            | Self::Float4x4 => 4,
            Self::U64 => 8,
            Self::Array { elem_align, .. } => elem_align,
            Self::Struct { align, .. } => align,
        }
    }

    fn format_slang_decl(self, name: &str) -> String {
        match self {
            Self::F32 => format!("float {name}"),
            Self::U32 => format!("uint {name}"),
            Self::U64 => format!("uint64_t {name}"),
            Self::Float2 => format!("float2 {name}"),
            Self::Float3 => format!("float3 {name}"),
            Self::Float4 => format!("float4 {name}"),
            Self::Int3 => format!("int3 {name}"),
            Self::Uint4 => format!("uint4 {name}"),
            Self::Float4x4 => format!("float4x4 {name}"),
            Self::Array {
                elem, count_expr, ..
            } => format!("{elem} {name}[{count_expr}]"),
            Self::Struct { slang, .. } => format!("{slang} {name}"),
        }
    }
}

struct FieldSpec {
    slang_name: &'static str,
    rust_field: Option<&'static str>,
    ty: FieldType,
}

impl FieldSpec {
    const fn same(name: &'static str, ty: FieldType) -> Self {
        Self {
            slang_name: name,
            rust_field: Some(name),
            ty,
        }
    }

    const fn mapped(slang_name: &'static str, rust_field: &'static str, ty: FieldType) -> Self {
        Self {
            slang_name,
            rust_field: Some(rust_field),
            ty,
        }
    }

    const fn slang_only(slang_name: &'static str, ty: FieldType) -> Self {
        Self {
            slang_name,
            rust_field: None,
            ty,
        }
    }
}

struct StructSpec {
    slang_name: &'static str,
    rust_path: &'static str,
    expected_size: usize,
    fields: &'static [FieldSpec],
}

use FieldSpec as F;
use FieldType as T;

const VSM_LEVELS_COUNT: usize = crate::layout::VSM_PAGE_WIDTHS.len();

const SHARED_STRUCTS: &[StructSpec] = &[
    // 1. 24-byte slim static vertex
    StructSpec {
        slang_name: "VertexData",
        rust_path: "engine_assets::GpuVertex",
        expected_size: 24,
        fields: &[
            F::same("pos", T::Float3),
            F::same("oct_normal", T::U32),
            F::same("uv", T::Float2),
        ],
    },
    // 2. 8-byte skinning side-stream
    StructSpec {
        slang_name: "GpuSkinVertex",
        rust_path: "engine_assets::GpuSkinVertex",
        expected_size: 8,
        fields: &[
            F::same("joints_u8x4", T::U32),
            F::same("weights_u8x4", T::U32),
        ],
    },
    // 3. 40-byte persistent mesh table entry
    StructSpec {
        slang_name: "GpuMeshTableEntry",
        rust_path: "crate::GpuMeshTableEntry",
        expected_size: 40,
        fields: &[
            F::same("vertex_bda", T::U64),
            F::same("skin_verts_bda", T::U64),
            F::same("index_bda", T::U64),
            F::same("cluster_asset_bda", T::U64),
            F::same("mesh_flags", T::U32),
            F::same("index_count", T::U32),
        ],
    },
    // 4. 48-byte previous-frame affine transform
    StructSpec {
        slang_name: "GpuPrevModel",
        rust_path: "crate::GpuPrevModel",
        expected_size: 48,
        fields: &[
            F::same("row0", T::Float4),
            F::same("row1", T::Float4),
            F::same("row2", T::Float4),
        ],
    },
    // 5. 864-byte per-frame camera & scene table uniform header
    StructSpec {
        slang_name: "GpuCamera",
        rust_path: "crate::GpuCamera",
        expected_size: 864,
        fields: &[
            F::same("view", T::Float4x4),
            F::same("proj", T::Float4x4),
            F::same("view_proj", T::Float4x4),
            F::same("inv_view_proj", T::Float4x4),
            F::same("prev_view_proj", T::Float4x4),
            F::same("shadow_direction_radius", T::Float4),
            F::same("shadow_view_proj_far", T::Float4x4),
            F::same(
                "frustum_planes",
                T::Array {
                    elem: "float4",
                    count_expr: "6",
                    count_val: 6,
                    elem_size: 16,
                    elem_align: 4,
                },
            ),
            F::same("camera_world_pos", T::Float4),
            F::same("sun_dir_and_hour", T::Float4),
            F::same("camera_response", T::Float4),
            F::same("screen_and_counts", T::Uint4),
            F::same("jitter_and_flags", T::Float4),
            F::same("scene_origin_delta", T::Float4),
            F::same("shadow_cascade_params", T::Float4),
            F::same("mesh_table_bda", T::U64),
            F::same("prev_models_bda", T::U64),
            F::same("svt_page_table_bda", T::U64),
            F::same("primary_shadow_light_idx", T::U32),
            F::same("camera_flags", T::U32),
            F::same("geom_root_table_bda", T::U64),
            F::same("geom_stream_pool_bda", T::U64),
            F::same("feedback_mask", T::U32),
            F::same("shadow_streaming", T::U32),
            F::same("geom_feedback_bda", T::U64),
            F::same("geom_page_used_bits_bda", T::U64),
            F::same("assembly_transforms_bda", T::U64),
            F::same("cull_materials_bda", T::U64),
            F::same("expansion_groups", T::U32),
            F::same("culling_flags", T::U32),
            F::same("cull_limits", T::Float4),
            F::same("surface_bda", T::U64),
            F::same("vis_frame_bda", T::U64),
            F::same("world_lights", T::U64),
            F::same("world_light_grid", T::U64),
            F::mapped("cacheAnchor", "cache_anchor", T::Int3),
            F::mapped("skyRevision", "sky_revision", T::U32),
            F::mapped("cacheFraction", "cache_fraction", T::Float3),
            F::mapped("surfaceEpoch", "surface_epoch", T::U32),
            F::mapped("primaryLights", "primary_lights", T::U64),
            F::mapped("skySh", "sky_sh", T::U64),
            F::mapped("previousEye", "previous_eye", T::Float4),
            F::mapped("previousJitter", "previous_jitter", T::Float2),
            F::mapped("atmosphere", "atmosphere_bda", T::U64),
            F::same("rvt_table_bda", T::U64),
            F::same("tess_offsets_bda", T::U64),
            F::same("tess_verts_indices_bda", T::U64),
            F::same("tess_pad", T::U64),
        ],
    },
    // 6. 96-byte atmosphere & cloud frame descriptor (`AtmosphereFrame` in Rust)
    StructSpec {
        slang_name: "GpuAtmosphereParams",
        rust_path: "crate::snapshot::AtmosphereFrame",
        expected_size: 96,
        fields: &[
            F::mapped("aerial_and_airglow", "params.aerial_and_airglow", T::Float4),
            F::mapped("horizon_haze", "params.horizon_haze", T::Float4),
            F::mapped("cloud_layer", "params.cloud_layer", T::Float4),
            F::mapped("cloud_wind", "params.cloud_wind", T::Float4),
            F::mapped("atmosphere_globals", "params.atmosphere_globals", T::Float4),
            F::mapped("cloud_origin", "origin", T::Float2),
            F::mapped("cloud_slot", "slot", T::U32),
            F::mapped("key_light", "key", T::U32),
        ],
    },
    // 6B. 112-byte stylized rendering, penumbra post-process & ramp-driven cloud sky params
    StructSpec {
        slang_name: "GpuStylizedParams",
        rust_path: "crate::GpuStylizedParams",
        expected_size: 112,
        fields: &[
            F::same("penumbra_params", T::Float4),
            F::same("penumbra_color_range", T::Float4),
            F::same("shadow_tint_sky", T::Float4),
            F::same("sky_zenith_cloud", T::Float4),
            F::same("sky_horizon_haze", T::Float4),
            F::same("cloud_lit_params", T::Float4),
            F::same("cloud_shadow_drift", T::Float4),
        ],
    },
    // 7. 64-byte physical light record
    StructSpec {
        slang_name: "GpuLight",
        rust_path: "crate::GpuLight",
        expected_size: 64,
        fields: &[
            F::same("pos_and_range", T::Float4),
            F::same("dir_and_type", T::Float4),
            F::same("color_and_power", T::Float4),
            F::same("shape_params", T::Float4),
        ],
    },
    // 8. 240-byte scene-agnostic GPU material record
    StructSpec {
        slang_name: "GpuMaterial",
        rust_path: "crate::GpuMaterial",
        expected_size: 240,
        fields: &[
            F::same("base_color", T::Float4),
            F::same("pbr_params", T::Float4),
            F::same("emissive_and_coat", T::Float4),
            F::same("tex_slots", T::Uint4),
            F::same("extra_slots", T::Uint4),
            F::same("custom_vec0", T::Float4),
            F::same("custom_vec1", T::Float4),
            F::same("displacement", T::Float4),
            F::same("coat", T::Float4),
            F::same("medium", T::Float4),
            F::same("absorption", T::Float3),
            F::same("revision", T::U32),
            F::same("parameter", T::Float4),
            F::same("program", T::U64),
            F::same("texture_mask", T::U32),
            F::same("visibility_offset", T::U32),
            F::same("tess_params", T::Float4),
            F::same("tess_extra", T::Uint4),
        ],
    },
    // 9. 64-byte (1x L2 cache line) Nanite Assembly part placement
    StructSpec {
        slang_name: "GpuAssemblyPart",
        rust_path: "crate::GpuAssemblyPart",
        expected_size: 64,
        fields: &[
            F::same("local_row0", T::Float4),
            F::same("local_row1", T::Float4),
            F::same("local_row2", T::Float4),
            F::same("part_mesh_idx", T::U32),
            F::same("part_material_idx", T::U32),
            F::same("parent_bone_idx", T::U32),
            F::same("tint_packed", T::U32),
        ],
    },
    // 10. 96-byte persistent GPUScene instance record
    StructSpec {
        slang_name: "GpuDrawInstance",
        rust_path: "crate::GpuDrawInstance",
        expected_size: 96,
        fields: &[
            F::same("model_row0", T::Float4),
            F::same("model_row1", T::Float4),
            F::same("model_row2", T::Float4),
            F::same("bounds_sphere", T::Float4),
            F::same("tint_packed", T::U32),
            F::same("mesh_and_material", T::U32),
            F::same("prev_model_and_group", T::U32),
            F::same("skin_offset", T::U32),
            F::same("prev_skin_offset", T::U32),
            F::same("flags_and_skin", T::U32),
            F::same("assembly_slice", T::U32),
            F::same("motion_key", T::U32),
        ],
    },
    // 11. 100-byte tightly packed dirty-slot GPUScene scatter patch (zero dead padding)
    StructSpec {
        slang_name: "GpuInstancePatch",
        rust_path: "crate::GpuInstancePatch",
        expected_size: 100,
        fields: &[
            F::same("dst_slot", T::U32),
            F::same(
                "inst",
                T::Struct {
                    slang: "GpuDrawInstance",
                    size: 96,
                    align: 4,
                },
            ),
        ],
    },
    // 12. Global world surface parameters, including the dry palette transform.
    StructSpec {
        slang_name: "GpuWorldSurfaceParams",
        rust_path: "engine_assets::GpuWorldSurfaceParams",
        expected_size: engine_gpu_abi::WORLD_SURFACE_BYTES,
        fields: &[
            F::same("triplanar_scales", T::Float4),
            F::same("coat_altitude", T::Float4),
            F::same("coat_tint_rough", T::Float4),
            F::same("strata_tint_strength", T::Float4),
            F::same("strata_mask_params", T::Float4),
            F::same("ground_mask_params", T::Float4),
            F::same("ground_tint_prop_alt", T::Float4),
            F::same("weather_and_globals", T::Float4),
            F::same("palette_r", T::Float3),
            F::same("palette_g", T::Float3),
            F::same("palette_b", T::Float3),
            F::same("palette_weight", T::F32),
        ],
    },
    // 13. 200-byte per-frame visibility & shading-bin address descriptor
    StructSpec {
        slang_name: "GpuVisFrameDesc",
        rust_path: "crate::GpuVisFrameDesc",
        expected_size: 200,
        fields: &[
            F::same("camera_bda", T::U64),
            F::same("vis64_bda", T::U64),
            F::same("instances_bda", T::U64),
            F::same("materials_bda", T::U64),
            F::same("skin_mats_bda", T::U64),
            F::same("vt_table_bda", T::U64),
            F::same("feedback_bda", T::U64),
            F::same("vis_tri_p1_bda", T::U64),
            F::same("vis_tri_p2_bda", T::U64),
            F::same("vis_brick_p1_bda", T::U64),
            F::same("vis_brick_p2_bda", T::U64),
            F::same("soft_brick_p1_bda", T::U64),
            F::same("soft_brick_p2_bda", T::U64),
            F::same("trad_vis_p1_bda", T::U64),
            F::same("trad_vis_p2_bda", T::U64),
            F::same("mat_pixel_list_bda", T::U64),
            F::same("mat_bin_meta_bda", T::U64),
            F::same("mat_args_bda", T::U64),
            F::same("cluster_args_bda", T::U64),
            F::same("shading_mask_bda", T::U64),
            F::same("world_surface_bda", T::U64),
            F::same("svt_feedback_bda", T::U64),
            F::same("soft_tri_p1_bda", T::U64),
            F::same("soft_tri_p2_bda", T::U64),
            F::same("nearest_depth_bda", T::U64),
        ],
    },
    // 14. 176-byte Virtual Shadow Map clipmap frame descriptor
    StructSpec {
        slang_name: "GpuVsmFrame",
        rust_path: "crate::GpuVsmFrame",
        expected_size: 176,
        fields: &[
            F::same("world_to_sun", T::Float4x4),
            F::same(
                "levels",
                T::Array {
                    elem: "int4",
                    count_expr: "VSM_LEVELS",
                    count_val: VSM_LEVELS_COUNT,
                    elem_size: 16,
                    elem_align: 4,
                },
            ),
            F::same("limits", T::Uint4),
            F::same("view_center", T::Float4),
        ],
    },
    // 15. 64-byte (1x L2 cache line) NDAG 8-way BVH node
    StructSpec {
        slang_name: "GpuBvhNode",
        rust_path: "engine_assets::GpuBvhNode",
        expected_size: 64,
        fields: &[
            F::same("lod_sphere", T::Float4),
            F::same("box_center", T::Float3),
            F::same("max_error", T::F32),
            F::same("box_extent", T::Float3),
            F::same("bone_mask", T::U32),
            F::same("first_child_or_group", T::U32),
            F::same("child_count_and_level", T::U32),
            F::same("frontier", T::U32),
            F::same("sphere_radius", T::F32),
        ],
    },
    // 16. 64-byte NDAG physical geometry page header
    StructSpec {
        slang_name: "GpuGeomPageHeader",
        rust_path: "engine_assets::GpuGeomPageHeader",
        expected_size: 64,
        fields: &[
            F::same("cluster_count", T::U32),
            F::same("meshlets_off", T::U32),
            F::same("vertices_off", T::U32),
            F::same("skin_verts_off", T::U32),
            F::same("triangles_off", T::U32),
            F::same("bricks_off", T::U32),
            F::same("cells_off", T::U32),
            F::same("bone_inf_off", T::U32),
            F::same("payload_bytes", T::U32),
            F::same("page_flags", T::U32),
            F::same("runtime_asset_id", T::U32),
            F::same("resource_page_idx", T::U32),
            F::mapped("_pad0", "_pad", T::U32),
            F::slang_only("_pad1", T::U32),
            F::slang_only("_pad2", T::U32),
            F::slang_only("_pad3", T::U32),
        ],
    },
    // 17. 32-byte paged NDAG cluster group
    StructSpec {
        slang_name: "GpuClusterGroup",
        rust_path: "engine_assets::GpuPagedClusterGroup",
        expected_size: 32,
        fields: &[
            F::same("bounds_sphere", T::Float4),
            F::same("geometric_error", T::F32),
            F::same("parent_error", T::F32),
            F::same("resident_page_cluster", T::U32),
            F::same("count_and_page", T::U32),
        ],
    },
    // 18. 64-byte (1x L2 cache line) unified triangle / voxel cluster descriptor
    StructSpec {
        slang_name: "GpuMeshlet",
        rust_path: "engine_assets::GpuMeshlet",
        expected_size: 64,
        fields: &[
            F::same("lod_sphere", T::Float4),
            F::same("box_center", T::Float3),
            F::same("cluster_error", T::F32),
            F::same("box_extent", T::Float3),
            F::same("sphere_radius", T::F32),
            F::same("vertex_off_and_cnt", T::U32),
            F::same("tri_off_and_cnt", T::U32),
            F::same("bone_off_and_meta", T::U32),
            F::same("flags", T::U32),
        ],
    },
    // 19. 32-byte (1/2 L2 cache line) sparse 4x4x4 voxel brick
    StructSpec {
        slang_name: "GpuVoxelBrick",
        rust_path: "engine_assets::GpuVoxelBrick",
        expected_size: 32,
        fields: &[
            F::same("origin_size", T::Float4),
            F::same("rev_occ_lo", T::U32),
            F::same("rev_occ_hi", T::U32),
            F::same("bounds_and_meta", T::U32),
            F::same("cell_offset", T::U32),
        ],
    },
    // 20. 24-byte occupied voxel cell with SGGX normal distribution
    StructSpec {
        slang_name: "GpuVoxelCell",
        rust_path: "engine_assets::GpuVoxelCell",
        expected_size: 24,
        fields: &[
            F::same("material", T::U32),
            F::same("color_rough", T::U32),
            F::same("emission", T::U32),
            F::same("properties", T::U32),
            F::same("packed_normal", T::U32),
            F::same("exposed_mask", T::U32),
        ],
    },
    // 21. 64-byte per-asset paged cluster DAG BDA descriptor
    StructSpec {
        slang_name: "GpuClusterAsset",
        rust_path: "engine_assets::GpuClusterAsset",
        expected_size: 64,
        fields: &[
            F::same("bvh_bda", T::U64),
            F::same("groups_bda", T::U64),
            F::same("bvh_node_count", T::U32),
            F::same("group_count", T::U32),
            F::same("meshlet_count", T::U32),
            F::same("bvh_depth", T::U32),
            F::same("voxel_cluster_count", T::U32),
            F::same("root_group_start", T::U32),
            F::same("root_group_count", T::U32),
            F::same("root_max_error", T::F32),
            F::same("runtime_asset_id", T::U32),
            F::same("num_root_pages", T::U32),
            F::same("num_streaming_pages", T::U32),
            F::same("flags", T::U32),
        ],
    },
    // 22. 64-byte dynamic RVT stamp/decal overlay record
    StructSpec {
        slang_name: "GpuRvtStamp",
        rust_path: "crate::GpuRvtStamp",
        expected_size: 64,
        fields: &[
            F::same("center_extents", T::Float4),
            F::same("dir_strength", T::Float4),
            F::same("color_rough", T::Float4),
            F::same("meta", T::Float4),
        ],
    },
    // 23. 96-byte Runtime Virtual Texture volume descriptor
    StructSpec {
        slang_name: "GpuRvtVolume",
        rust_path: "crate::GpuRvtVolume",
        expected_size: 96,
        fields: &[
            F::same("world_bounds", T::Float4),
            F::same("dims_and_id", T::Uint4),
            F::same("atlas_slots_flags", T::Uint4),
            F::same("height_and_blend", T::Float4),
            F::same("page_table_bda", T::U64),
            F::same("stamps_bda", T::U64),
            F::same("reserved0", T::U64),
            F::same("reserved1", T::U64),
        ],
    },
    // 24. 400-byte per-frame table of active RVT volumes (`cam.rvt_table_bda`)
    StructSpec {
        slang_name: "GpuRvtVolumeTable",
        rust_path: "crate::GpuRvtVolumeTable",
        expected_size: 400,
        fields: &[
            F::same("volume_count", T::U32),
            F::same("active_surface_vol", T::U32),
            F::same("active_height_vol", T::U32),
            F::same("pad0", T::U32),
            F::same(
                "volumes",
                T::Array {
                    elem: "GpuRvtVolume",
                    count_expr: "RVT_MAX_VOLUMES",
                    count_val: crate::layout::rvt::MAX_VOLUMES as usize,
                    elem_size: 96,
                    elem_align: 8,
                },
            ),
        ],
    },
];

/// Niagara GPU VFX structs shared between `engine-vfx`, `render-effects`, and `shaders/effects/niagara_common.slang`.
const VFX_STRUCTS: &[StructSpec] = &[
    StructSpec {
        slang_name: "GpuVfxParticle",
        rust_path: "engine_vfx::GpuVfxParticle",
        expected_size: 64,
        fields: &[
            FieldSpec::same("pos_age", FieldType::Float4),
            FieldSpec::same("vel_life", FieldType::Float4),
            FieldSpec::same("size_rot", FieldType::Float4),
            FieldSpec::same("meta", FieldType::Uint4),
        ],
    },
    StructSpec {
        slang_name: "GpuVfxEmitterDesc",
        rust_path: "engine_vfx::GpuVfxEmitterDesc",
        expected_size: 256,
        fields: &[
            FieldSpec::same("origin_scale", FieldType::Float4),
            FieldSpec::same("rotation", FieldType::Float4),
            FieldSpec::same("gravity_drag", FieldType::Float4),
            FieldSpec::same("curl_ground", FieldType::Float4),
            FieldSpec::same("vortex_axis_strength", FieldType::Float4),
            FieldSpec::same("attractor_pos_strength", FieldType::Float4),
            FieldSpec::same("bounce_render", FieldType::Float4),
            FieldSpec::same("render_flags", FieldType::Uint4),
            FieldSpec::same(
                "color_stops",
                FieldType::Array {
                    elem: "float4",
                    count_expr: "4",
                    count_val: 4,
                    elem_size: 16,
                    elem_align: 4,
                },
            ),
            FieldSpec::same("size_stops", FieldType::Float4),
            FieldSpec::same("extra", FieldType::Float4),
            FieldSpec::same("pad0", FieldType::Float4),
            FieldSpec::same("pad1", FieldType::Float4),
        ],
    },
    StructSpec {
        slang_name: "GpuVfxSpawnBatch",
        rust_path: "engine_vfx::GpuVfxSpawnBatch",
        expected_size: 112,
        fields: &[
            FieldSpec::same("header", FieldType::Uint4),
            FieldSpec::same("shape_a", FieldType::Float4),
            FieldSpec::same("shape_b", FieldType::Float4),
            FieldSpec::same("vel_dir_spread", FieldType::Float4),
            FieldSpec::same("speed_life", FieldType::Float4),
            FieldSpec::same("size_rot", FieldType::Float4),
            FieldSpec::same("tint_seed", FieldType::Float4),
        ],
    },
    StructSpec {
        slang_name: "GpuVfxRibbonQuad",
        rust_path: "engine_vfx::GpuVfxRibbonQuad",
        expected_size: 112,
        fields: &[
            FieldSpec::same("p0_u0", FieldType::Float4),
            FieldSpec::same("p1_u1", FieldType::Float4),
            FieldSpec::same("p2_erosion", FieldType::Float4),
            FieldSpec::same("p3_scroll", FieldType::Float4),
            FieldSpec::same("color0", FieldType::Float4),
            FieldSpec::same("color1", FieldType::Float4),
            FieldSpec::same("params", FieldType::Float4),
        ],
    },
];

const HUD_STRUCTS: &[StructSpec] = &[
    StructSpec {
        slang_name: "GpuHudPrimitive",
        rust_path: "engine_hud::GpuHudPrimitive",
        expected_size: 32,
        fields: &[
            F::same("x", T::U32),
            F::same("y", T::U32),
            F::same("width", T::U32),
            F::same("height", T::U32),
            F::same("rgba", T::U32),
            F::same("mask_lo", T::U32),
            F::same("mask_hi", T::U32),
            F::same("glyph_scale", T::U32),
        ],
    },
    StructSpec {
        slang_name: "GpuHudTile",
        rust_path: "engine_hud::GpuHudTile",
        expected_size: 16,
        fields: &[
            F::same("x", T::U32),
            F::same("y", T::U32),
            F::same("first", T::U32),
            F::same("count", T::U32),
        ],
    },
];

/// Emit matching headers and assertions together. Each ABI owner includes its own checks.
pub(crate) fn write_engine_structs(out_dir: &Path) {
    for (name, table) in [
        ("engine", SHARED_STRUCTS),
        ("vfx", VFX_STRUCTS),
        ("hud", HUD_STRUCTS),
    ] {
        let (slang, checks) = render_struct_table(table);
        fs::write(out_dir.join(format!("{name}_structs.slang")), slang)
            .expect("write Slang ABI header");
        fs::write(out_dir.join(format!("{name}_struct_checks.rs")), checks)
            .expect("write Rust ABI assertions");
    }
}

fn render_struct_table(specs: &[StructSpec]) -> (String, String) {
    let mut slang = String::from(
        "// AUTO-GENERATED by engine-shader-build/src/structs.rs — DO NOT EDIT BY HAND.\n\
         // Scalar layout (-fvk-use-scalar-layout) matching Rust #[repr(C)] field-for-field.\n\n",
    );
    let mut checks = String::from(
        "// AUTO-GENERATED by engine-shader-build/src/structs.rs — DO NOT EDIT BY HAND.\n\
         // Compile-time Rust <-> Slang ABI size and field-offset verification.\n\
         const _: () = {\n",
    );

    for spec in specs {
        let mut offset = 0usize;
        let mut max_align = 1usize;
        writeln!(
            slang,
            "// {} bytes (Rust: {})",
            spec.expected_size, spec.rust_path
        )
        .unwrap();
        writeln!(slang, "struct {} {{", spec.slang_name).unwrap();
        writeln!(
            checks,
            "    assert!(std::mem::size_of::<{}>() == {});",
            spec.rust_path, spec.expected_size
        )
        .unwrap();

        for field in spec.fields {
            let align = field.ty.align();
            max_align = max_align.max(align);
            assert!(
                offset.is_multiple_of(align),
                "hidden padding before {}.{} (offset {offset}, align {align})",
                spec.slang_name,
                field.slang_name
            );
            writeln!(
                slang,
                "    {}; // +{}",
                field.ty.format_slang_decl(field.slang_name),
                offset
            )
            .unwrap();
            if let Some(rust_field) = field.rust_field {
                writeln!(
                    checks,
                    "    assert!(std::mem::offset_of!({}, {}) == {});",
                    spec.rust_path, rust_field, offset
                )
                .unwrap();
            }
            offset += field.ty.size();
        }

        assert!(
            offset.is_multiple_of(max_align),
            "tail padding in {} (offset {offset}, align {max_align})",
            spec.slang_name
        );
        assert_eq!(
            offset, spec.expected_size,
            "ABI size mismatch for {} (computed {offset}, expected {})",
            spec.slang_name, spec.expected_size
        );
        writeln!(slang, "}};\n").unwrap();
    }

    checks.push_str("};\n");
    (slang, checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_struct_schema_is_packed_and_generates_both_slang_and_rust_checks() {
        let (slang, checks) = render_struct_table(SHARED_STRUCTS);
        assert_eq!(SHARED_STRUCTS.len(), 25);
        assert!(slang.contains("struct GpuCamera {"));
        assert!(slang.contains("struct GpuDrawInstance {"));
        assert!(slang.contains("struct GpuVisFrameDesc {"));
        assert!(slang.contains("struct GpuVsmFrame {"));
        assert!(checks.contains("std::mem::size_of::<crate::GpuCamera>() == 864"));
        assert!(checks.contains("std::mem::offset_of!(crate::GpuCamera, atmosphere_bda) == 824"));
        assert!(checks.contains("std::mem::size_of::<crate::GpuAssemblyPart>() == 64"));
        assert!(checks.contains("std::mem::size_of::<crate::GpuVsmFrame>() == 176"));
        assert!(checks.contains(
            "std::mem::offset_of!(crate::snapshot::AtmosphereFrame, params.aerial_and_airglow) == 0"
        ));

        let (vfx_slang, vfx_checks) = render_struct_table(VFX_STRUCTS);
        let (hud, hud_checks) = render_struct_table(HUD_STRUCTS);
        assert!(hud.contains("struct GpuHudTile {"));
        assert!(
            hud_checks
                .contains("std::mem::offset_of!(engine_hud::GpuHudPrimitive, glyph_scale) == 28")
        );
        assert!(hud_checks.contains("std::mem::size_of::<engine_hud::GpuHudTile>() == 16"));
        assert_eq!(VFX_STRUCTS.len(), 4);
        assert!(vfx_slang.contains("struct GpuVfxParticle {"));
        assert!(vfx_slang.contains("struct GpuVfxEmitterDesc {"));
        assert!(vfx_slang.contains("struct GpuVfxSpawnBatch {"));
        assert!(vfx_slang.contains("struct GpuVfxRibbonQuad {"));
        assert!(vfx_checks.contains("std::mem::size_of::<engine_vfx::GpuVfxParticle>() == 64"));
        assert!(
            vfx_checks.contains(
                "std::mem::offset_of!(engine_vfx::GpuVfxEmitterDesc, color_stops) == 128"
            )
        );
    }
}
