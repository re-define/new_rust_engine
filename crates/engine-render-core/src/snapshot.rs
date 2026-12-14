use bytemuck::{Pod, Zeroable};
use engine_assets::{
    AssetRegistry, FOLIAGE_BONE_COUNT, FOLIAGE_WIND_VARIANTS, MaterialAsset, MeshAsset,
    ShadingModel,
};
pub use engine_assets::{GpuSkinVertex, GpuVertex, pack_oct_normal_snorm16x2, pack_skin_vertex};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_world::{ChunkResidency, LightKind, World};
use glam::{DVec3, Mat4, Vec3, Vec4};
use std::collections::HashMap;

/// 40-byte persistent Mesh Table Entry (`GpuMeshTableEntry` in `shaders/common.slang`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuMeshTableEntry {
    pub vertex_bda: u64,
    pub skin_verts_bda: u64,
    pub index_bda: u64,
    pub cluster_asset_bda: u64,
    pub mesh_flags: u32,
    pub index_count: u32,
}
const _: () = assert!(std::mem::size_of::<GpuMeshTableEntry>() == 40);

pub const MESH_FLAG_INDEX_U16: u32 = 1 << 0;
pub const MESH_FLAG_VOXEL_DAG: u32 = 1 << 1;

/// Shared `GpuDrawInstance.flags_and_skin` bit definitions matching `shaders/common.slang`.
pub const INST_FLAG_FOLIAGE: u32 = 1 << 0;
pub const INST_FLAG_WATER: u32 = 1 << 1;
pub const INST_FLAG_HLOD_PROXY: u32 = 1 << 3;
pub const INST_FLAG_CAST_SHADOW_NEAR: u32 = 1 << 4;
pub const INST_FLAG_CAST_SHADOW_FAR: u32 = 1 << 5;
pub const INST_FLAG_VSM_STATIC_SKIN: u32 = 1 << 6;
pub const INST_FLAG_CLUSTER_LOD: u32 = 1 << 24;

/// `GpuCamera.camera_flags` bit definitions matching `shaders/common.slang`.
pub const CAMERA_FLAG_RESET_HISTORY: u32 = 1 << 0;

/// 64-byte data-driven Atmosphere & Volumetric Fog parameter collection (`GpuAtmosphereParams`).
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuAtmosphereParams {
    /// x: base_density, y: height_density, z: base_height_m, w: height_falloff
    pub fog_height_params: [f32; 4],
    /// rgb: linear fog scattering albedo, w: 3D aerial perspective weight (0..1)
    pub fog_albedo_and_aerial: [f32; 4],
    /// x: band_center_y, y: band_half_height, z: dist_fade_start_m, w: dist_fade_end_m
    pub mist_band_params: [f32; 4],
    /// x: mist_density, y: ground_altitude_km, z: enable_fog (>0.5), w: hg_g
    pub mist_density_and_globals: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuAtmosphereParams>() == 64);

impl Default for GpuAtmosphereParams {
    fn default() -> Self {
        Self {
            fog_height_params: [0.0, 0.00022, -4.0, 0.018],
            fog_albedo_and_aerial: [0.75, 0.84, 0.92, 0.36],
            mist_band_params: [0.0, 1.0, 0.0, 1.0],
            mist_density_and_globals: [0.0, 0.18, 1.0, 0.62],
        }
    }
}

/// Minimum world bounding radius for Far Shadow Cascade casters (consistent across CPU & GPU!).
pub const FAR_SHADOW_MIN_RADIUS_M: f32 = 5.0;

/// Shared `cluster_args_buf` (`uint[212]`, 848B) word offsets matching `shaders/common.slang`.
pub mod cluster_args {
    pub const BVH_PING_A: u32 = 0;
    pub const BVH_PING_B: u32 = 4;
    pub const BVH_PASS2_A: u32 = 8;
    pub const BVH_PASS2_B: u32 = 12;
    pub const CAND_PASS1: u32 = 16;
    pub const CAND_PASS2: u32 = 20;
    pub const HW_TRI_PASS1: u32 = 24;
    pub const HW_TRI_PASS2: u32 = 28;
    pub const HW_BRICK_PASS1: u32 = 32;
    pub const HW_BRICK_PASS2: u32 = 36;
    pub const SHADOW_NEAR_TRI: u32 = 40;
    pub const SHADOW_FAR_TRI: u32 = 44;

    pub const STAT_BVH_NODES_VISITED: usize = 48;
    pub const STAT_GROUPS_SELECTED: usize = 49;
    pub const STAT_TRI_CLUSTERS_P1: usize = 50;
    pub const STAT_CLUSTERS_HIZ_CULLED: usize = 51;
    pub const STAT_CLUSTERS_RECOVERED: usize = 52;
    pub const STAT_HW_BRICKS: usize = 53;
    pub const STAT_MAIN_TRIS: usize = 54;
    pub const STAT_SHADOW_TRIS: usize = 55;
    pub const STAT_SHADOW_NEAR_CLUSTERS: usize = 56;
    pub const STAT_SHADOW_FAR_CLUSTERS: usize = 57;
    pub const STAT_SW_BRICKS: usize = 58;
    pub const STAT_SHADOW_BRICKS: usize = 59;
    pub const STAT_SHADED_PIXELS: usize = 60;
    pub const STAT_SW_BRICK_EARLY_Z_REJ: usize = 61;
    pub const STAT_SW_BRICK_TRACED_PX: usize = 62;
    pub const STAT_VOXEL_CLUSTERS: usize = 63;

    pub const SW_BRICK_PASS1: u32 = 64;
    pub const SW_BRICK_PASS2: u32 = 68;
    pub const SHADOW_FAR_BRICK: u32 = 72;
    pub const STAT_MAT_BIN_PIXELS_BASE: usize = 76;
    pub const HW_BRICK_SCATTER_P1: u32 = 82;
    pub const HW_BRICK_SCATTER_P2: u32 = 86;
    pub const STAT_ROOT_EARLY_TERM_CLUSTERS: usize = 90;

    pub const SW_TRI_PASS1: u32 = 92;
    pub const SW_TRI_PASS2: u32 = 96;
    pub const STAT_SW_TRI_CLUSTERS: usize = 100;

    pub const BVH_DEFERRED: u32 = 112;
    pub const STAT_BVH_HIZ_CULLED: usize = 116;

    pub const SHADOW_NEAR_BRICK: u32 = 128;
    pub const SHADOW_RETRY: u32 = 140;
    pub use crate::layout::{DAG_SHADOW_NODES, DAG_SHADOW_RANGES, STAT_SHADOW_SPILL};
    pub use crate::layout::{
        STAT_CELL_HIZ, STAT_CELL_REJECT, STAT_COMPLEX_NODES, STAT_DOUBLE_GROUPS,
        STAT_INSTANCE_DEFER, STAT_INSTANCE_RECOVER, STAT_QUEUE_OVERFLOW, STAT_RANGE_CLUSTERS,
        STAT_SHADOW_SHARED, STAT_SIMPLE_NODES, STAT_STREAM_REQUESTS,
    };
    pub const WORD_COUNT: usize = DAG_SHADOW_RANGES as usize + 4;
    pub const BYTE_COUNT: usize = WORD_COUNT * std::mem::size_of::<u32>();
    pub const BVH_MAIN: [u32; 8] = [
        BVH_PING_A,
        BVH_PING_B,
        BVH_PASS2_A,
        BVH_PASS2_B,
        104,
        108,
        132,
        136,
    ];
    pub const BVH_RECOVERY: [u32; 8] = [BVH_DEFERRED, 120, 124, 144, 148, 152, 156, 160];
}

/// 48-byte dynamic-only previous-frame affine transform (`GpuPrevModel`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuPrevModel {
    pub row0: [f32; 4],
    pub row1: [f32; 4],
    pub row2: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuPrevModel>() == 48);

#[inline]
pub fn pack_unorm8x4(c: [f32; 4]) -> u32 {
    let r = (c[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let g = (c[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let b = (c[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let a = (c[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    r | (g << 8) | (b << 16) | (a << 24)
}

#[inline]
pub fn mat4_to_rows3(m: Mat4) -> [[f32; 4]; 3] {
    [
        [m.x_axis.x, m.y_axis.x, m.z_axis.x, m.w_axis.x],
        [m.x_axis.y, m.y_axis.y, m.z_axis.y, m.w_axis.y],
        [m.x_axis.z, m.y_axis.z, m.z_axis.z, m.w_axis.z],
    ]
}

/// Camera & celestial frame uniform buffer (BDA-addressed).
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuCamera {
    pub view: [[f32; 4]; 4],
    pub proj: [[f32; 4]; 4],
    pub view_proj: [[f32; 4]; 4],
    pub inv_view_proj: [[f32; 4]; 4],
    pub prev_view_proj: [[f32; 4]; 4],
    pub shadow_view_proj: [[f32; 4]; 4],
    pub shadow_view_proj_far: [[f32; 4]; 4],
    pub frustum_planes: [[f32; 4]; 6],
    pub camera_world_pos: [f32; 4],
    pub sun_dir_and_hour: [f32; 4],
    pub moon_dir_and_wind: [f32; 4],
    pub sky_and_exposure: [f32; 4],
    pub screen_and_counts: [u32; 4],
    pub jitter_and_flags: [f32; 4],
    pub scene_origin_delta: [f32; 4],
    /// x: near_cascade_half_m, y: far_cascade_half_m, z: near_shadow_err_m, w: far_shadow_err_m
    pub shadow_cascade_params: [f32; 4],
    pub mesh_table_bda: u64,
    pub prev_models_bda: u64,
    pub svt_page_table_bda: u64,
    /// Explicit index into `lights[]` for the primary shadow-casting light (`u32::MAX` = none).
    pub primary_shadow_light_idx: u32,
    pub camera_flags: u32,
    /// P2 Real Paged Virtual Geometry Physical Pools (`GpuOnly` 64 KiB Root / 128 KiB Streaming) + Feedback!
    pub geom_root_pool_bda: u64,
    pub geom_stream_pool_bda: u64,
    pub feedback_mask: u32,
    pub shadow_streaming: u32,
    pub geom_feedback_bda: u64,
    pub geom_page_used_bits_bda: u64,
    /// Persistent `GpuOnly` `AssemblyTransforms` SSBO (`GpuAssemblyPart[]`) for zero-flattening Nanite Assemblies!
    pub assembly_transforms_bda: u64,
    pub cull_materials_bda: u64,
    pub expansion_groups: u32,
    pub culling_flags: u32,
    /// X = DAG error tolerance, Y/Z = software size limits, W = near plane.
    pub cull_limits: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuCamera>() == 784);

/// Cache-line aligned 64-byte physical light shared by all light kinds.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C, align(64))]
pub struct GpuLight {
    pub pos_and_range: [f32; 4],
    pub dir_and_type: [f32; 4],
    pub color_and_power: [f32; 4],
    pub shape_params: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuLight>() == 64);

/// 128-byte scene-agnostic GPU material record pointing to Bindless/SVT texture slots + generic custom params.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuMaterial {
    pub base_color: [f32; 4],
    pub pbr_params: [f32; 4],
    /// rgb: direct linear HDR emissive radiance, w: per-material top-coat strength scale
    pub emissive_and_coat: [f32; 4],
    /// x: albedo, y: uv_lut, z: normal_gl, w: orm
    pub tex_slots: [u32; 4],
    /// x: detail_a, y: detail_b, z: detail_c, w: `MaterialFlags` bitmask
    pub extra_slots: [u32; 4],
    /// Generic material parameters slot 0:
    /// - Foliage (`VERTEX_PALETTE`): rgb = secondary_color, w = tip_blend
    /// - Water: rgb = foam_color, w = foam_strength
    pub custom_vec0: [f32; 4],
    /// Generic material parameters slot 1:
    /// - Foliage (`VERTEX_PALETTE`): rgb = tip_color, w = spatial_variation
    /// - Water: x = wave_speed, y = world_wave_amp, z = uv_flow_speed, w = uv_disp_amp
    pub custom_vec1: [f32; 4],
    pub displacement: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuMaterial>() == 128);

/// 80-byte persistent `GpuOnly` Nanite Assembly Part transform record (`AssemblyTransforms` SSBO),
/// shared ONCE per unique `NaniteAssemblyAsset` across all GPU instances referencing it!
/// Matches `GpuAssemblyPart` in `shaders/common.slang`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct GpuAssemblyPart {
    pub local_row0: [f32; 4],
    pub local_row1: [f32; 4],
    pub local_row2: [f32; 4],
    pub part_mesh_idx: u32,
    pub part_material_idx: u32,
    /// Parent bone index (`0xFFFFFFFF` = rigid, or `0..skin_count-1` for dual-frame skeletal socket!).
    pub parent_bone_idx: u32,
    /// `unorm8x4` per-placement RGBA tint (multiplied with parent `GpuDrawInstance.tint_packed`).
    pub tint_packed: u32,
    /// Shared part local bounding sphere (`xyz` center, `w` radius) in part-local coordinates.
    pub part_bounds_sphere: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuAssemblyPart>() == 80);

/// 112-byte persistent `GpuOnly` GPUScene Instance with native zero-flattening Nanite Assembly
/// slice indexing (`assembly_transform_offset/count`), matching `GpuDrawInstance` in `shaders/common.slang`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct GpuDrawInstance {
    pub model_row0: [f32; 4],
    pub model_row1: [f32; 4],
    pub model_row2: [f32; 4],
    pub bounds_sphere: [f32; 4],
    pub tint_packed: u32,
    pub mesh_idx: u32,
    pub material_idx: u32,
    pub prev_model_idx: u32,
    pub skin_offset: u32,
    pub prev_skin_offset: u32,
    pub flags_and_skin: u32,
    pub batch_and_base: u32,
    /// Start index into persistent `AssemblyTransforms` SSBO (`0` when non-assembly).
    pub assembly_transform_offset: u32,
    /// Number of `GpuAssemblyPart` micro-instances (`0` = regular single-mesh instance!).
    pub assembly_transform_count: u32,
    pub motion_key: u32,
    pub motion_invalid: u32,
}
const _: () = assert!(std::mem::size_of::<GpuDrawInstance>() == 112);

/// 128-byte (2 exact cache lines!) dirty patch record scattered into persistent `GpuOnly`
/// `instances_gpu_buf` by `gpu_scene_scatter.slang`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuInstancePatch {
    pub dst_slot: u32,
    pub _p0: u32,
    pub _p1: u32,
    pub _p2: u32,
    pub inst: GpuDrawInstance,
}
const _: () = assert!(std::mem::size_of::<GpuInstancePatch>() == 128);

use crate::layout::VSM_PAGE_WIDTHS;

/// 192-byte GPU Virtual Shadow Map (VSM) 5-Level Camera-Centered Clipmap Frame Descriptor
/// matching `GpuVsmFrame` in `shaders/common.slang`.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVsmFrame {
    pub world_to_sun: [[f32; 4]; 4],
    pub levels: [[i32; 4]; VSM_PAGE_WIDTHS.len()],
    pub limits: [u32; 4],
    pub view_center: [f32; 4],
    pub cascade_params: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuVsmFrame>() == 192);

/// 192-byte per-frame Visibility + Per-Pixel Shading Bin + VirtualTexture + WorldSurface BDA table
/// matching `GpuVisFrameDesc` in `shaders/common.slang`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVisFrameDesc {
    pub camera_bda: u64,
    pub vis64_bda: u64,
    pub instances_bda: u64,
    pub materials_bda: u64,
    pub skin_mats_bda: u64,
    pub vt_table_bda: u64,
    pub feedback_bda: u64,
    pub vis_tri_p1_bda: u64,
    pub vis_tri_p2_bda: u64,
    pub vis_brick_p1_bda: u64,
    pub vis_brick_p2_bda: u64,
    pub soft_brick_p1_bda: u64,
    pub soft_brick_p2_bda: u64,
    pub trad_vis_p1_bda: u64,
    pub trad_vis_p2_bda: u64,
    pub mat_pixel_list_bda: u64,
    pub mat_bin_meta_bda: u64,
    pub mat_args_bda: u64,
    pub cluster_args_bda: u64,
    pub shading_mask_bda: u64,
    pub world_surface_bda: u64,
    pub svt_feedback_bda: u64,
    pub soft_tri_p1_bda: u64,
    pub soft_tri_p2_bda: u64,
}
const _: () = assert!(std::mem::size_of::<GpuVisFrameDesc>() == 192);

/// 128-byte GPU->CPU asynchronous telemetry & streaming demand feedback packet (`uint[32]`),
/// read back on retired frame slot `N - 2` with zero pipeline stalls!
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuFeedbackPacket {
    pub raw: [u32; 32],
}
const _: () = assert!(std::mem::size_of::<GpuFeedbackPacket>() == 128);

impl GpuFeedbackPacket {
    pub fn shadow_jobs(&self) -> [u32; 4] {
        [self.raw[10], self.raw[11], self.raw[12], self.raw[13]]
    }

    pub fn shadow_pressure(&self) -> f32 {
        let [vb, fb, vt, ft] = self.shadow_jobs();
        (vb.max(fb) as f32 / self.raw[15].max(1) as f32)
            .max(vt.max(ft) as f32 / self.raw[16].max(1) as f32)
    }

    pub fn frustum_visible(&self) -> u32 {
        self.raw[0]
    }
    pub fn hiz_culled_pass1(&self) -> u32 {
        self.raw[1]
    }
    pub fn hiz_recovered_pass2(&self) -> u32 {
        self.raw[2]
    }
    pub fn shadow_near_visible(&self) -> u32 {
        self.raw[3]
    }
    pub fn shadow_far_visible(&self) -> u32 {
        self.raw[4]
    }
    pub fn vsm_requested(&self) -> u32 {
        self.raw[6]
    }
    pub fn vsm_cache_hits(&self) -> u32 {
        self.raw[7]
    }
    pub fn vsm_dirty_updates(&self) -> u32 {
        self.raw[8]
    }
    pub fn vsm_pool_used(&self) -> u32 {
        self.raw[9]
    }
}

#[derive(Clone, Debug)]
pub struct CameraSnapshot {
    pub world_pos: DVec3,
    pub target: DVec3,
    pub fov_y_rad: f32,
    pub near: f32,
    pub aspect: f32,
    pub width: u32,
    pub height: u32,
    pub hour_of_day: f32,
    pub sun_toward_sky: Vec3,
    pub moon_toward_sky: Vec3,
    pub wind_strength: f32,
    pub exposure_ev: f32,
    pub jitter_ndc: [f32; 2],
}

impl CameraSnapshot {
    /// Camera-relative view matrix (camera sits at origin `(0,0,0)` for zero float jitter).
    pub fn view_matrix(&self) -> Mat4 {
        let forward = (self.target - self.world_pos).as_vec3().normalize_or_zero();
        let f = if forward.length_squared() < 1e-6 {
            Vec3::NEG_Z
        } else {
            forward
        };
        Mat4::look_to_rh(Vec3::ZERO, f, Vec3::Y)
    }

    /// Unjittered Reverse-Z infinite-far Vulkan projection matrix (used for crisp TAA motion vectors).
    pub fn proj_matrix_unjittered(&self) -> Mat4 {
        let f = 1.0 / (self.fov_y_rad * 0.5).tan();
        let near = self.near.max(0.05);
        Mat4::from_cols_array_2d(&[
            [f / self.aspect.max(0.1), 0.0, 0.0, 0.0],
            [0.0, -f, 0.0, 0.0],
            [0.0, 0.0, 0.0, -1.0],
            [0.0, 0.0, near, 0.0],
        ])
    }

    /// Reverse-Z infinite-far Vulkan projection matrix (`Y` flipped for Vulkan clip space).
    pub fn proj_matrix_reverse_z(&self) -> Mat4 {
        let mut m = self.proj_matrix_unjittered();
        m.z_axis.x += self.jitter_ndc[0];
        m.z_axis.y += self.jitter_ndc[1];
        m
    }

    fn shadow_light(&self) -> (Vec3, Vec3) {
        let key_dir = if self.sun_toward_sky.y >= 0.08 {
            self.sun_toward_sky
        } else {
            self.moon_toward_sky
        };
        let light_dir = key_dir.normalize_or_zero();
        let l = if light_dir.length_squared() < 1e-4 {
            Vec3::new(-0.5, 0.8, 0.3).normalize()
        } else {
            light_dir
        };
        let up = if l.y.abs() > 0.98 { Vec3::Z } else { Vec3::Y };
        (l, up)
    }

    /// Camera-relative orthographic Reverse-Z shadow cascade matrix with light-space texel snapping
    /// to eliminate shadow-edge crawling/swimming across large streamed worlds.
    pub fn shadow_view_proj_cascade(&self, half: f32, eye_dist: f32, far: f32) -> Mat4 {
        let (l, up) = self.shadow_light();
        let light_right = up.cross(l).normalize();
        let light_up = l.cross(light_right).normalize();
        let near = 1.0f32;

        // Snap shadow focus in light-space texel grid increments (2*half / 2048) in full f64 LWC
        // precision BEFORE subtracting `self.world_pos`, preventing shadow crawl far from world origin!
        let texel_world = (2.0 * half as f64) / f64::from(crate::layout::FAR_SHADOW_RES);
        let lr_d = light_right.as_dvec3();
        let lu_d = light_up.as_dvec3();
        let l_d = l.as_dvec3();
        let rx = (self.target.dot(lr_d) / texel_world).round() * texel_world;
        let ry = (self.target.dot(lu_d) / texel_world).round() * texel_world;
        let rz = self.target.dot(l_d);
        let snapped_world = lr_d * rx + lu_d * ry + l_d * rz;

        let focus = (snapped_world - self.world_pos).as_vec3();
        let eye = focus + l * eye_dist;
        let view = Mat4::look_at_rh(eye, focus, up);

        let proj = Mat4::from_cols_array_2d(&[
            [1.0 / half, 0.0, 0.0, 0.0],
            [0.0, -1.0 / half, 0.0, 0.0],
            [0.0, 0.0, 1.0 / (far - near), 0.0],
            [0.0, 0.0, far / (far - near), 1.0],
        ]);
        proj * view
    }

    /// Cascade 0 (Near ±100m @ 2048²): crisp shadows for NPCs, arches, bridge deck & physics props
    /// with 380m sunward clearance so tall 280m alpine peaks never clip behind the shadow camera!
    pub fn shadow_view_proj(&self) -> Mat4 {
        self.shadow_view_proj_cascade(100.0, 380.0, 820.0)
    }

    /// Extract 5 normalized infinite Reverse-Z camera frustum planes `(L, R, B, T, Near)` in
    /// camera-relative world space for GPU-driven Compute Frustum Culling (`cull_frustum.slang`).
    pub fn frustum_planes(&self) -> [[f32; 4]; 6] {
        let m = self.proj_matrix_unjittered() * self.view_matrix();
        let row = |i: usize| Vec4::new(m.x_axis[i], m.y_axis[i], m.z_axis[i], m.w_axis[i]);
        let r0 = row(0);
        let r1 = row(1);
        let r2 = row(2);
        let r3 = row(3);
        let norm_p = |p: Vec4| -> [f32; 4] {
            let len = Vec3::new(p.x, p.y, p.z).length().max(1e-6);
            (p / len).to_array()
        };
        [
            norm_p(r3 + r0), // Left:   x + w >= 0
            norm_p(r3 - r0), // Right:  w - x >= 0
            norm_p(r3 + r1), // Bottom: y + w >= 0
            norm_p(r3 - r1), // Top:    w - y >= 0
            norm_p(r3 - r2), // Near (Reverse-Z z <= w): w - z >= 0
            [0.0, 0.0, 0.0, 1.0],
        ]
    }

    /// Cascade 1 (Far ±720m @ 2048²): 1.44 km directional shadow coverage including distant
    /// full-detail islands AND low-poly HLOD proxy chunks!
    pub fn shadow_view_proj_far(&self) -> Mat4 {
        self.shadow_view_proj_cascade(720.0, 460.0, 1250.0)
    }

    /// Build the 5-Level Camera-Centered Virtual Shadow Map (VSM) Clipmap descriptor (`GpuVsmFrame`)
    /// with world-space page-snapped clipmap origins and exact sun-angle consistency (zero drift/strobing!).
    pub fn build_vsm_frame(&self, _frame_index: u64) -> GpuVsmFrame {
        let (l, up) = self.shadow_light();
        let r = up.cross(l).normalize();
        let u = l.cross(r).normalize();

        // Rows = [light_right, light_up, light_dir, (0,0,0,1)] in Slang column-major layout
        let world_to_sun = Mat4::from_cols(
            Vec4::new(r.x, u.x, l.x, 0.0),
            Vec4::new(r.y, u.y, l.y, 0.0),
            Vec4::new(r.z, u.z, l.z, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        );

        // Full f64 LWC projection into light-space clipmap page indices (zero precision loss at >10 km!)
        let dir_to_target = (self.target - self.world_pos)
            .as_vec3()
            .clamp_length_max(32.0);
        let vsm_center_w = self.world_pos + dir_to_target.as_dvec3();
        let r_d = r.as_dvec3();
        let u_d = u.as_dvec3();
        let l_d = l.as_dvec3();
        let center_lx = vsm_center_w.dot(r_d);
        let center_ly = vsm_center_w.dot(u_d);
        let focus_sun_z = self.target.dot(l_d) as f32;

        // Camera motion can reuse absolute light pages. A change in quantized
        // light direction invalidates all static depths in the old projection.
        let qx = (l.x * 4096.0).round() as i32;
        let qy = (l.y * 4096.0).round() as i32;
        let qz = (l.z * 4096.0).round() as i32;
        let light_hash = (qx.wrapping_mul(73_856_093)
            ^ qy.wrapping_mul(19_349_663)
            ^ qz.wrapping_mul(83_492_791))
            | 1;

        let mut levels = [[0i32; 4]; VSM_PAGE_WIDTHS.len()];
        for (idx, &pw) in VSM_PAGE_WIDTHS.iter().enumerate() {
            let pw_d = pw as f64;
            let ox = (center_lx / pw_d).floor() as i32 - 4;
            let oy = (center_ly / pw_d).floor() as i32 - 4;
            levels[idx] = [ox, oy, pw.to_bits() as i32, light_hash];
        }

        GpuVsmFrame {
            world_to_sun: world_to_sun.to_cols_array_2d(),
            levels,
            limits: [8, 128, 256, crate::PageBudgets::default().shadow_updates],
            view_center: [center_lx as f32, center_ly as f32, focus_sun_z, focus_sun_z],
            cascade_params: [380.0, 820.0, 460.0, 1250.0],
        }
    }
}

mod columns;
use columns::RenderColumns;
pub use columns::{
    RenderBounds, RenderGeometry, RenderItem, RenderMotion, RenderSkin, RenderSurface,
    RenderTransform, RenderView,
};

/// Completely immutable, zero-entity-pointer RenderSnapshot handed from Game Thread -> Render Thread.
#[derive(Clone)]
pub struct RenderSnapshot {
    pub time: engine_core::time::FrameTime,
    pub camera: CameraSnapshot,
    pub prev_view_proj: Mat4,
    pub selected_entity: Option<EntityId>,
    pub scene: RenderScene,
}

/// Render-facing data only. No ECS row addresses, archetype IDs or World references.
#[derive(Clone)]
pub struct RenderScene {
    transient: RenderColumns,
    batches: Vec<RenderBatch>,
    instance_count: usize,
    pub lights: Vec<GpuLight>,
    pub light_entities: Vec<EntityId>,
    pub primary_shadow_light_idx: u32,
    pub skin_matrices: Vec<Mat4>,
}
#[derive(Clone, Debug)]
enum RenderBatch {
    Shared(std::sync::Arc<RenderColumns>),
    Transient(std::ops::Range<usize>),
}
impl RenderScene {
    pub fn instance_count(&self) -> usize {
        self.instance_count
    }
    pub fn instance_batches(&self) -> impl Iterator<Item = RenderView<'_>> {
        self.batches.iter().map(|b| match b {
            RenderBatch::Shared(p) => p.view(0..p.len()),
            RenderBatch::Transient(r) => self.transient.view(r.clone()),
        })
    }
    pub fn instances(&self) -> impl Iterator<Item = RenderItem<'_>> {
        self.batches.iter().flat_map(|b| {
            let (columns, range) = match b {
                RenderBatch::Shared(page) => (page.as_ref(), 0..page.len()),
                RenderBatch::Transient(r) => (&self.transient, r.clone()),
            };
            range.map(move |i| columns.item(i))
        })
    }
}
/// Deterministic spatial foliage wind-variant index shared by GPU skinning & CPU bone sockets.
#[inline]
pub fn foliage_wind_variant(world_pos: DVec3) -> usize {
    let h = ((world_pos.x.floor() as i64).wrapping_mul(73856093)
        ^ (world_pos.z.floor() as i64).wrapping_mul(19349663)) as usize;
    h % FOLIAGE_WIND_VARIANTS
}

/// CPU storage returned only after the render thread has finished reading
/// the immutable snapshot. No GPU resource or simulation reference is retained.
#[derive(Default)]
pub struct SnapshotBuffers {
    items: RenderColumns,
    skin: Vec<Mat4>,
    batches: Vec<RenderBatch>,
    lights: Vec<GpuLight>,
    light_entities: Vec<EntityId>,
}

impl RenderSnapshot {
    pub fn into_buffers(mut self) -> SnapshotBuffers {
        // Release page references now, even when the buffer pool stays idle.
        self.scene.batches.clear();
        SnapshotBuffers {
            items: self.scene.transient,
            skin: self.scene.skin_matrices,
            batches: self.scene.batches,
            lights: self.scene.lights,
            light_entities: self.scene.light_entities,
        }
    }
}

mod frame_column;
pub use frame_column::{FrameColumn, SkinSlices};
mod extract;
pub use extract::{ExtractionCache, RenderPageStats, RenderWorld, SnapshotInput};

#[allow(clippy::too_many_arguments)]
pub fn encode_material_gpu(
    mat: &MaterialAsset,
    albedo_slot: u32,
    uv_lut_slot: u32,
    normal_slot: u32,
    orm_slot: u32,
    detail_a_slot: u32,
    detail_b_slot: u32,
    detail_c_slot: u32,
) -> GpuMaterial {
    let shading_code = match mat.shading {
        ShadingModel::Pbr => 0.0,
        ShadingModel::Toon => 1.0,
        ShadingModel::Foliage => 2.0,
        ShadingModel::Water => 3.0,
        ShadingModel::Emitter => 4.0,
        ShadingModel::Terrain => 5.0,
    };
    let mut mat_flags = mat.flags.0;
    if uv_lut_slot != u32::MAX {
        mat_flags |= engine_assets::MaterialFlags::UV_LUT.0;
    }
    let (custom_vec0, custom_vec1) = match mat.shading {
        ShadingModel::Water => (
            [
                mat.water_foam_color[0],
                mat.water_foam_color[1],
                mat.water_foam_color[2],
                mat.water_foam_strength,
            ],
            mat.water_wave_params,
        ),
        _ => (
            [
                mat.vertex_palette_secondary[0],
                mat.vertex_palette_secondary[1],
                mat.vertex_palette_secondary[2],
                mat.vertex_palette_tip_blend,
            ],
            [
                mat.vertex_palette_tip[0],
                mat.vertex_palette_tip[1],
                mat.vertex_palette_tip[2],
                mat.vertex_palette_variation,
            ],
        ),
    };
    GpuMaterial {
        base_color: mat.base_color,
        pbr_params: [mat.metallic, mat.roughness, mat.alpha_cutoff, shading_code],
        emissive_and_coat: [
            mat.emissive[0],
            mat.emissive[1],
            mat.emissive[2],
            mat.coat_strength,
        ],
        tex_slots: [albedo_slot, uv_lut_slot, normal_slot, orm_slot],
        extra_slots: [detail_a_slot, detail_b_slot, detail_c_slot, mat_flags],
        custom_vec0,
        custom_vec1,
        displacement: [
            mat.max_world_offset
                .abs()
                .max(if matches!(mat.shading, ShadingModel::Water) {
                    mat.water_wave_params[1].abs()
                } else {
                    0.
                }),
            mat.max_local_displacement.abs(),
            0.,
            0.,
        ],
    }
}

#[cfg(test)]
mod tests;
