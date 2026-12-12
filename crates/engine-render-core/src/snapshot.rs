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
pub const INST_FLAG_TOMBSTONE: u32 = 1 << 31;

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

/// Shared `cluster_args_buf` (`uint[144]`, 576B) word offsets matching `shaders/common.slang`.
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
    pub const WORD_COUNT: usize = SHADOW_RETRY as usize + 4;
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
    pub const BVH_RECOVERY: [u32; 3] = [BVH_DEFERRED, 120, 124];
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
}
const _: () = assert!(std::mem::size_of::<GpuCamera>() == 752);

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

/// 112-byte scene-agnostic GPU material record pointing to Bindless/SVT texture slots + generic custom params.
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
}
const _: () = assert!(std::mem::size_of::<GpuMaterial>() == 112);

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
    pub time_s: f32,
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

    /// Camera-relative orthographic Reverse-Z shadow cascade matrix with light-space texel snapping
    /// to eliminate shadow-edge crawling/swimming across large streamed worlds.
    pub fn shadow_view_proj_cascade(&self, half: f32, eye_dist: f32, far: f32) -> Mat4 {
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
        let near = 1.0f32;
        let up = if l.y.abs() > 0.98 { Vec3::Z } else { Vec3::Y };
        let light_right = up.cross(l).normalize();
        let light_up = l.cross(light_right).normalize();

        // Snap shadow focus in light-space texel grid increments (2*half / 2048) in full f64 LWC
        // precision BEFORE subtracting `self.world_pos`, preventing shadow crawl far from world origin!
        let texel_world = (2.0 * half as f64) / 2048.0;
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
    pub fn build_vsm_frame(&self, frame_index: u64) -> GpuVsmFrame {
        let _ = frame_index;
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

#[derive(Clone, Debug)]
pub struct ExtractedRenderItem {
    pub entity: EntityId,
    pub mesh: AssetHandle<MeshAsset>,
    pub material: AssetHandle<MaterialAsset>,
    /// Optional GPU-native zero-flattening `NaniteAssemblyAsset` handle (`AssetId::INVALID` for regular meshes).
    pub assembly: AssetId,
    pub tags: EntityTags,
    pub model: Mat4,
    pub prev_model: Mat4,
    pub motion_valid: bool,
    pub tint: [f32; 4],
    pub skin_offset: u32,
    pub prev_skin_offset: u32,
    pub skin_count: u32,
    pub residency: ChunkResidency,
    pub bounds_center_rel: [f32; 3],
    pub bounds_radius: f32,
    pub world_pos: DVec3,
    pub bounds_center_world: DVec3,
    pub is_dynamic_transform: bool,
}

/// Completely immutable, zero-entity-pointer RenderSnapshot handed from Game Thread -> Render Thread.
#[derive(Clone)]
pub struct RenderSnapshot {
    pub frame_index: u64,
    pub delta_time_s: f32,
    pub camera: CameraSnapshot,
    pub prev_view_proj: Mat4,
    pub items: Vec<ExtractedRenderItem>,
    pub lights: Vec<GpuLight>,
    /// Explicit index into `lights[]` for the primary directional shadow caster (`u32::MAX` = none).
    pub primary_shadow_light_idx: u32,
    pub skin_matrices: Vec<Mat4>,
    pub selected_entity: Option<EntityId>,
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
    items: Vec<ExtractedRenderItem>,
    skin: Vec<Mat4>,
}

impl RenderSnapshot {
    pub fn into_buffers(self) -> SnapshotBuffers {
        SnapshotBuffers {
            items: self.items,
            skin: self.skin_matrices,
        }
    }
}

fn reuse_vec<T>(mut buffer: Vec<T>, needed: usize) -> Vec<T> {
    buffer.clear();
    // Release an outlier after a large population or residency drop.
    if buffer.capacity() > needed.saturating_mul(4)
        && buffer.capacity() * std::mem::size_of::<T>() > 4 * 1024 * 1024
    {
        return Vec::with_capacity(needed);
    }
    buffer.reserve(needed);
    buffer
}

#[derive(Default)]
pub struct ExtractionCache {
    spare_items: Vec<ExtractedRenderItem>,
    blocks: HashMap<engine_core::BlockId, StaticBlock>,
    asset_revision: u64,
    foliage_offsets: (Option<u32>, Option<u32>),
    pub reused_items: usize,
    /// Interpolated visual poses never feed back into simulation or movement.
    pub display: HashMap<EntityId, (DVec3, glam::Quat)>,
}

impl ExtractionCache {
    pub fn begin_frame(&mut self, buffers: SnapshotBuffers, skin_capacity: usize) -> Vec<Mat4> {
        self.spare_items = buffers.items;
        reuse_vec(buffers.skin, skin_capacity)
    }
}

struct StaticBlock {
    slot: u32,
    version: u64,
    residency: ChunkResidency,
    used: bool,
    items: Vec<ExtractedRenderItem>,
}

/// Extract an immutable `RenderSnapshot` from the chunked `World` at the end of a Game Thread tick.
/// Converts all double-precision chunk positions to Camera-Relative float32 and packs Light Entities
/// into 64B `GpuLight`s.
#[allow(clippy::too_many_arguments)]
pub fn extract_snapshot(
    frame_index: u64,
    delta_time_s: f32,
    world: &World,
    assets: &AssetRegistry,
    camera: CameraSnapshot,
    prev_view_proj: Mat4,
    prev_world_models: &mut HashMap<EntityId, (DVec3, Mat4)>,
    entity_skin_slices: &HashMap<EntityId, (u32, u32)>,
    entity_prev_skin_slices: &HashMap<EntityId, (u32, u32)>,
    foliage_skin_base: Option<u32>,
    prev_foliage_skin_base: Option<u32>,
    skin_matrices: Vec<Mat4>,
    selected_entity: Option<EntityId>,
) -> RenderSnapshot {
    extract_snapshot_cached(
        frame_index,
        delta_time_s,
        world,
        assets,
        camera,
        prev_view_proj,
        prev_world_models,
        entity_skin_slices,
        entity_prev_skin_slices,
        foliage_skin_base,
        prev_foliage_skin_base,
        skin_matrices,
        selected_entity,
        &mut ExtractionCache::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn extract_snapshot_cached(
    frame_index: u64,
    delta_time_s: f32,
    world: &World,
    assets: &AssetRegistry,
    camera: CameraSnapshot,
    prev_view_proj: Mat4,
    prev_world_models: &mut HashMap<EntityId, (DVec3, Mat4)>,
    entity_skin_slices: &HashMap<EntityId, (u32, u32)>,
    entity_prev_skin_slices: &HashMap<EntityId, (u32, u32)>,
    foliage_skin_base: Option<u32>,
    prev_foliage_skin_base: Option<u32>,
    skin_matrices: Vec<Mat4>,
    selected_entity: Option<EntityId>,
    cache: &mut ExtractionCache,
) -> RenderSnapshot {
    let revision = assets.revision();
    let offsets = (foliage_skin_base, prev_foliage_skin_base);
    if cache.asset_revision != revision || cache.foliage_offsets != offsets {
        cache.blocks.clear();
        cache.asset_revision = revision;
        cache.foliage_offsets = offsets;
    }
    cache.reused_items = 0;
    prev_world_models.retain(|id, _| world.is_alive(*id));
    let mut items = reuse_vec(
        std::mem::take(&mut cache.spare_items),
        world.last_streaming_stats.total_entities as usize,
    );
    let mut dir_lights: Vec<(GpuLight, bool)> = Vec::new();
    let mut local_lights = Vec::new();
    let mut mesh_meta_cache: HashMap<AssetId, Option<([f32; 3], f32, bool)>> =
        HashMap::with_capacity(64);
    let mut asm_meta_cache: HashMap<AssetId, Option<([f32; 3], f32, bool)>> =
        HashMap::with_capacity(16);

    world.for_each_block(|bid, chunk_origin, residency, authored| {
        use engine_world::block_soa;
        let header = world.arena.header(bid);
        let start = items.len();
        if authored
            && let Some(block) = cache.blocks.get_mut(&bid)
            && (block.slot, block.version, block.residency)
                == (header.chunk_slot, header.version, residency)
        {
            block.used = true;
            cache.reused_items += block.items.len();
            // Preserve world-space bounds and orientation. Both motion-vector matrices use
            // the current view origin, even across a floating-origin shift.
            items.extend(block.items.iter().map(|cached| {
                let mut item = cached.clone();
                item.model.w_axis = (item.world_pos - camera.world_pos).as_vec3().extend(1.0);
                item.prev_model = item.model;
                item.bounds_center_rel = (item.bounds_center_world - camera.world_pos)
                    .as_vec3()
                    .to_array();
                item
            }));
            return;
        }
        let bytes = world.arena.block_bytes(bid);
        let mut cacheable = authored;
        for i in 0..block_soa::block_count(bytes) {
            let row = block_soa::read_row(bytes, i);
            let display = cache.display.get(&row.id);
            let (world_pos, rotation) = display.copied().unwrap_or_else(|| {
                let pos = if header.chunk_slot == engine_world::world::PERSISTENT_CHUNK_SLOT {
                    world.world_position(row.id).unwrap()
                } else {
                    chunk_origin + row.transform.pos().as_dvec3()
                };
                (pos, row.transform.rot())
            });
            cacheable &= !row
                .tags
                .intersects(EntityTags::LIGHT | EntityTags::MOVABLE | EntityTags::HAS_SKELETON);
            // 1. Light Entities -> 64B GpuLight
            if row.tags.contains(EntityTags::LIGHT)
                && let Some(light) = world.lights.get(&row.id)
            {
                let rel_pos = (world_pos - camera.world_pos).as_vec3();
                let aim_dir = (rotation * Vec3::NEG_Z).normalize_or_zero();
                let (mut shape_params, range) = match light.kind {
                    LightKind::Directional {
                        angular_radius_deg,
                        sky_fraction,
                    } => ([angular_radius_deg, 0.0, sky_fraction, 0.0], 0.0),
                    LightKind::Point { range, radius } => ([radius, 0.0, 0.0, 0.0], range),
                    LightKind::Spot {
                        range,
                        inner_cone_deg,
                        outer_cone_deg,
                        radius,
                    } => (
                        [
                            radius,
                            inner_cone_deg.to_radians().cos(),
                            outer_cone_deg.to_radians().cos(),
                            0.0,
                        ],
                        range,
                    ),
                    LightKind::RectArea {
                        width,
                        height,
                        range,
                        two_sided,
                    } => (
                        [width, height, 0.0, if two_sided { 1.0 } else { 0.0 }],
                        range,
                    ),
                    LightKind::DiskArea {
                        radius,
                        range,
                        two_sided,
                    } => ([radius, 0.0, 0.0, if two_sided { 1.0 } else { 0.0 }], range),
                    LightKind::TubeArea {
                        length,
                        radius,
                        range,
                    } => ([radius, length, 0.0, 0.0], range),
                    LightKind::Hemisphere { ground_color } => (
                        [ground_color[0], ground_color[1], ground_color[2], 0.0],
                        0.0,
                    ),
                };
                // Integer flags in a float lane preserve the 64-byte light ABI.
                if light.casts_shadows {
                    shape_params[3] += 2.0;
                }
                let gpu_l = GpuLight {
                    pos_and_range: [rel_pos.x, rel_pos.y, rel_pos.z, range],
                    dir_and_type: [
                        aim_dir.x,
                        aim_dir.y,
                        aim_dir.z,
                        light.kind.type_code() as f32,
                    ],
                    color_and_power: [
                        light.color[0],
                        light.color[1],
                        light.color[2],
                        light.intensity,
                    ],
                    shape_params,
                };
                if matches!(light.kind, LightKind::Directional { .. }) {
                    dir_lights.push((gpu_l, light.casts_shadows));
                } else {
                    local_lights.push(gpu_l);
                }
            }

            // 2. Visible Renderable Entities -> ExtractedRenderItem (regular mesh OR GPU-native Nanite Assembly!)
            if !row.tags.contains(EntityTags::VISIBLE) {
                continue;
            }
            let asm_id = world
                .assemblies()
                .get(&row.id)
                .copied()
                .unwrap_or(AssetId::INVALID);
            if !asm_id.is_valid() && !row.mesh.is_valid() {
                continue;
            }
            let mesh_h = AssetHandle::<MeshAsset>::new(row.mesh);
            let mat_h = AssetHandle::<MaterialAsset>::new(if row.material.is_valid() {
                row.material
            } else {
                AssetId::INVALID
            });
            let Some((bounds_center, bounds_radius, has_joints)) = (if asm_id.is_valid() {
                *asm_meta_cache.entry(asm_id).or_insert_with(|| {
                    let asm = assets.get(
                        AssetHandle::<engine_assets::NaniteAssemblyAsset>::new(asm_id),
                    )?;
                    let mut bmin = Vec3::splat(f32::INFINITY);
                    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
                    // Even a rigid part may inherit a moving parent bone.
                    let mut any_joints = asm.placements.iter().any(|p| p.bone_index != u32::MAX);
                    let mut part_spheres: Vec<([f32; 3], f32, bool)> =
                        Vec::with_capacity(asm.parts.len());
                    for part in &asm.parts {
                        if let Some(pm) = assets.get(part.mesh) {
                            if !pm.joints.is_empty() {
                                any_joints = true;
                            }
                            part_spheres.push((
                                pm.bounds_center,
                                pm.bounds_radius,
                                !pm.joints.is_empty(),
                            ));
                        } else {
                            part_spheres.push(([0.0; 3], 1.0, false));
                        }
                    }
                    for pl in &asm.placements {
                        if let Some(&(pc, pr, _)) = part_spheres.get(pl.part_index as usize) {
                            let c = pl.local_transform.transform_point3(Vec3::from_array(pc));
                            let sx = pl.local_transform.x_axis.truncate().length();
                            let sy = pl.local_transform.y_axis.truncate().length();
                            let sz = pl.local_transform.z_axis.truncate().length();
                            let r = pr * sx.max(sy).max(sz).max(0.01);
                            bmin = bmin.min(c - Vec3::splat(r));
                            bmax = bmax.max(c + Vec3::splat(r));
                        }
                    }
                    let (bc, br) = if bmax.x >= bmin.x {
                        let c = 0.5 * (bmin + bmax);
                        let r = (0.5 * (bmax - bmin)).length().max(asm.bounds_radius);
                        (c.to_array(), r)
                    } else {
                        (
                            [0.0, asm.bounds_radius * 0.5, 0.0],
                            asm.bounds_radius.max(1.0),
                        )
                    };
                    Some((bc, br, any_joints))
                })
            } else {
                *mesh_meta_cache.entry(row.mesh).or_insert_with(|| {
                    assets
                        .get(mesh_h)
                        .map(|m| (m.bounds_center, m.bounds_radius, !m.joints.is_empty()))
                })
            }) else {
                continue;
            };

            let model = Mat4::from_scale_rotation_translation(
                row.transform.scl(),
                rotation,
                (world_pos - camera.world_pos).as_vec3(),
            );
            const DYNAMIC_MASK: EntityTags = EntityTags(
                EntityTags::MOVABLE.0
                    | EntityTags::PHYSICS_ACTIVE.0
                    | EntityTags::DYNAMIC_BODY.0
                    | EntityTags::KINEMATIC.0,
            );
            let is_dynamic_transform = display.is_some()
                || row.tags.intersects(DYNAMIC_MASK)
                || entity_skin_slices.contains_key(&row.id)
                || world.bone_attachments.contains_key(&row.id);
            let mut motion_valid = true;
            let prev_model = if is_dynamic_transform {
                let pm = prev_world_models
                    .get(&row.id)
                    .map(|(prev_wp, prev_rot_scl)| {
                        let rel = (*prev_wp - camera.world_pos).as_vec3();
                        Mat4::from_translation(rel) * *prev_rot_scl
                    })
                    .unwrap_or_else(|| {
                        motion_valid = false;
                        model
                    });
                let rot_scl = Mat4::from_scale_rotation_translation(
                    row.transform.scl(),
                    rotation,
                    Vec3::ZERO,
                );
                prev_world_models.insert(row.id, (world_pos, rot_scl));
                pm
            } else {
                // Static world transform: `prev_vp` is already rebased to current camera-relative space,
                // so `prev_vp * model` equals `prev_vp_old * model_old` identically without 26k HashMap ops!
                model
            };

            // Assign either Character UAF dual-frame skin slice OR 12-Bone Foliage Nanite Skin slice (zero WPO!)
            let (skin_offset, prev_skin_offset, skin_count) =
                if let Some(&(off, cnt)) = entity_skin_slices.get(&row.id) {
                    let prev_off = entity_prev_skin_slices
                        .get(&row.id)
                        .filter(|&&(_, pc)| pc == cnt)
                        .map(|&(po, _)| po)
                        .unwrap_or_else(|| {
                            motion_valid = false;
                            off
                        });
                    (off, prev_off, cnt)
                } else if let Some(base) = foliage_skin_base
                    && has_joints
                    && (row.tags.contains(EntityTags::WIND_ANIMATED)
                        || row.tags.contains(EntityTags::VOXEL_FOLIAGE))
                {
                    let variant = foliage_wind_variant(world_pos);
                    let rel_off = (variant * FOLIAGE_BONE_COUNT) as u32;
                    let curr_off = base + rel_off;
                    let prev_off = prev_foliage_skin_base
                        .map(|pb| pb + rel_off)
                        .unwrap_or_else(|| {
                            motion_valid = false;
                            curr_off
                        });
                    (curr_off, prev_off, FOLIAGE_BONE_COUNT as u32)
                } else {
                    (u32::MAX, u32::MAX, 0)
                };

            // Exact world & camera-relative bounding sphere for GPU-driven culling + persistent GPUScene diffing!
            let scl = row.transform.scl();
            let max_scl = scl.x.abs().max(scl.y.abs()).max(scl.z.abs()).max(0.01);
            let rot_scl_mat = Mat4::from_scale_rotation_translation(scl, rotation, Vec3::ZERO);
            let bounds_offset_w = rot_scl_mat.transform_point3(Vec3::from_array(bounds_center));
            let bounds_center_world = world_pos + bounds_offset_w.as_dvec3();
            let center_rel = (bounds_center_world - camera.world_pos).as_vec3();
            let world_radius = (bounds_radius * max_scl).max(row.bounds[3]);

            items.push(ExtractedRenderItem {
                entity: row.id,
                mesh: mesh_h,
                material: mat_h,
                assembly: asm_id,
                tags: row.tags,
                model,
                prev_model,
                motion_valid,
                tint: row.tint,
                skin_offset,
                prev_skin_offset,
                skin_count,
                residency,
                bounds_center_rel: center_rel.to_array(),
                bounds_radius: world_radius,
                world_pos,
                bounds_center_world,
                is_dynamic_transform,
            });
        }
        if cacheable && !items[start..].iter().any(|item| item.is_dynamic_transform) {
            cache.blocks.insert(
                bid,
                StaticBlock {
                    slot: header.chunk_slot,
                    version: header.version,
                    residency,
                    used: true,
                    items: items[start..].to_vec(),
                },
            );
        }
    });
    cache
        .blocks
        .retain(|_, block| std::mem::take(&mut block.used));

    // Explicit shadow-casting light index (zero `"sun"` string heuristics!)
    let mut primary_shadow_light_idx = u32::MAX;
    let mut lights = Vec::with_capacity(dir_lights.len() + local_lights.len());
    for (gpu_l, casts_shadows) in dir_lights {
        if casts_shadows && primary_shadow_light_idx == u32::MAX {
            primary_shadow_light_idx = lights.len() as u32;
        }
        lights.push(gpu_l);
    }
    lights.extend(local_lights);

    RenderSnapshot {
        frame_index,
        delta_time_s,
        camera,
        prev_view_proj,
        items,
        lights,
        primary_shadow_light_idx,
        skin_matrices,
        selected_entity,
    }
}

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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_assets::{
        AssemblyPartPlacement, MaterialAsset, NaniteAssemblyAsset, NaniteAssemblyPart, primitives,
        skin_foliage_mesh,
    };
    use engine_world::{EntitySpawnDesc, StreamingConfig, World};
    use glam::Quat;

    #[test]
    fn indirect_dispatches_use_distinct_argument_ranges() {
        use cluster_args::*;
        let mut occupied = [false; WORD_COUNT];
        let raster = [
            CAND_PASS1,
            CAND_PASS2,
            HW_TRI_PASS1,
            HW_TRI_PASS2,
            HW_BRICK_PASS1,
            HW_BRICK_PASS2,
            SW_TRI_PASS1,
            SW_TRI_PASS2,
            SW_BRICK_PASS1,
            SW_BRICK_PASS2,
            SHADOW_NEAR_TRI,
            SHADOW_FAR_TRI,
            SHADOW_NEAR_BRICK,
            SHADOW_FAR_BRICK,
            SHADOW_RETRY,
            HW_BRICK_SCATTER_P1,
            HW_BRICK_SCATTER_P2,
        ];
        for word in BVH_MAIN.into_iter().chain(BVH_RECOVERY).chain(raster) {
            let start = word as usize;
            for field in &mut occupied[start..start + 4] {
                assert!(!*field, "overlapping group at word {word}");
                *field = true;
            }
        }
        assert!(!occupied[STAT_BVH_HIZ_CULLED]);
        assert!(!occupied[STAT_BVH_NODES_VISITED]);
    }

    fn test_camera() -> CameraSnapshot {
        CameraSnapshot {
            world_pos: DVec3::ZERO,
            target: DVec3::new(0.0, 0.0, -10.0),
            fov_y_rad: 1.0,
            near: 0.1,
            aspect: 16.0 / 9.0,
            width: 1280,
            height: 720,
            time_s: 0.0,
            hour_of_day: 12.0,
            sun_toward_sky: Vec3::Y,
            moon_toward_sky: Vec3::NEG_Y,
            wind_strength: 0.5,
            exposure_ev: 0.0,
            jitter_ndc: [0.0, 0.0],
        }
    }

    #[test]
    fn skin_motion_reprojects_into_previous_jittered_frame_after_rebase() {
        let assets = AssetRegistry::new();
        let mesh = assets.insert_named("moving", primitives::unit_cube());
        let mut world = World::new(StreamingConfig::default(), 1).unwrap();
        let mut old = test_camera();
        old.world_pos = DVec3::new(100_000.0, 0.0, 0.0);
        old.target += old.world_pos;
        old.jitter_ndc = [-0.0004, 0.001];
        let pos = old.world_pos + DVec3::new(0.0, 0.0, -5.0);
        let id = world
            .spawn(EntitySpawnDesc {
                mesh: mesh.id,
                world_position: pos,
                tags: EntityTags::VISIBLE | EntityTags::PERSISTENT | EntityTags::CLUSTER_LOD,
                ..Default::default()
            })
            .unwrap();
        let mut prev_models = HashMap::new();
        let slices = HashMap::from([(id, (0, 1))]);
        let mut extract = |world: &World, cam: CameraSnapshot, previous: &HashMap<_, _>| {
            let vp = old.proj_matrix_unjittered()
                * old.view_matrix()
                * Mat4::from_translation((cam.world_pos - old.world_pos).as_vec3());
            extract_snapshot(
                2,
                1. / 60.,
                world,
                &assets,
                cam,
                vp,
                &mut prev_models,
                &slices,
                previous,
                None,
                None,
                if previous.is_empty() {
                    vec![Mat4::IDENTITY]
                } else {
                    vec![Mat4::from_translation(Vec3::Y * 0.1), Mat4::IDENTITY]
                },
                None,
            )
        };
        let first = extract(&world, old.clone(), &HashMap::new());
        assert!(!first.items[0].motion_valid);
        world.set_world_transform(id, pos + DVec3::X * 0.25, Quat::IDENTITY, None);
        let mut cam = old.clone();
        cam.world_pos.x += 0.125;
        cam.jitter_ndc = [0.0002, -0.0005];
        let frame = extract(&world, cam.clone(), &HashMap::from([(id, (1, 1))]));
        let item = &frame.items[0];
        assert!(item.motion_valid);
        let vertex = Vec3::new(0.15, 0.3, 0.).extend(1.);
        let uv = |p: glam::Vec4| p.truncate().truncate() / p.w * 0.5 + 0.5;
        let jitter = |c: &CameraSnapshot| glam::Vec2::from_array(c.jitter_ndc) * 0.5;
        let current = uv(cam.proj_matrix_reverse_z()
            * cam.view_matrix()
            * item.model
            * frame.skin_matrices[item.skin_offset as usize]
            * vertex);
        let previous = uv(frame.prev_view_proj
            * item.prev_model
            * frame.skin_matrices[item.prev_skin_offset as usize]
            * vertex);
        let velocity = current + jitter(&cam) - previous;
        let reprojected = current - velocity + jitter(&cam) - jitter(&old);
        let expected = uv(old.proj_matrix_reverse_z()
            * old.view_matrix()
            * first.items[0].model
            * first.skin_matrices[0]
            * vertex);
        assert!(reprojected.abs_diff_eq(expected, 1e-6));
        assert!(velocity.x > 0. && velocity.y < 0.);
        let changed = extract(&world, cam, &HashMap::from([(id, (1, 2))]));
        assert!(!changed.items[0].motion_valid);
    }

    #[test]
    fn cached_blocks_rebase_and_invalidate_on_transform_asset_and_slot_reuse() {
        let assets = AssetRegistry::new();
        let mesh = assets.insert_named("cached", primitives::unit_cube());
        let mut w = World::new(StreamingConfig::default(), 1).unwrap();
        w.register_chunk_blueprint(engine_world::ChunkBlueprint {
            coord: glam::IVec3::ZERO,
            detail_entities: vec![EntitySpawnDesc {
                mesh: mesh.id,
                world_position: DVec3::X * 12.,
                ..Default::default()
            }],
            ..Default::default()
        });
        w.update_streaming(DVec3::ZERO).unwrap();
        let cam = test_camera();
        let extract = |w: &World, cache: &mut ExtractionCache, x: f64| {
            let mut eye = cam.clone();
            eye.world_pos.x = x;
            let frame = extract_snapshot_cached(
                1,
                1. / 60.,
                w,
                &assets,
                eye,
                Mat4::IDENTITY,
                &mut HashMap::new(),
                &HashMap::new(),
                &HashMap::new(),
                None,
                None,
                vec![Mat4::IDENTITY],
                None,
                cache,
            );
            assert_eq!(frame.items.len(), 1);
            let first = frame.items[0].clone();
            let ptr = frame.skin_matrices.as_ptr();
            let skin = cache.begin_frame(frame.into_buffers(), 1);
            assert!(skin.is_empty());
            assert_eq!(ptr, skin.as_ptr());
            first
        };
        let mut cache = ExtractionCache::default();
        let first = extract(&w, &mut cache, 0.);
        assert_eq!(cache.reused_items, 0);
        let next = extract(&w, &mut cache, 1000.);
        assert_eq!(cache.reused_items, 1);
        assert_eq!(next.model.w_axis.x, -988.);
        assert_eq!(next.model, next.prev_model);
        assert_eq!(
            next.bounds_center_rel[0],
            first.bounds_center_rel[0] - 1000.
        );
        w.set_world_transform(first.entity, DVec3::X * 15., Quat::IDENTITY, None);
        assert_eq!(extract(&w, &mut cache, 10.).model.w_axis.x, 5.);
        assert_eq!(cache.reused_items, 0);
        let mut changed = primitives::unit_cube();
        changed.bounds_radius = 35.;
        assets.insert_with_id(mesh.id, changed);
        assert_eq!(extract(&w, &mut cache, 0.).bounds_radius, 35.);
        w.update_streaming(DVec3::splat(5000.)).unwrap();
        w.update_streaming(DVec3::ZERO).unwrap();
        let fresh = extract(&w, &mut cache, 0.);
        assert_ne!(first.entity, fresh.entity);
        assert_eq!(fresh.world_pos.x, 12.);
    }

    #[test]
    fn gpu_native_zero_flattening_assembly_extracts_single_item_with_skin_and_tight_bounds() {
        let assets = AssetRegistry::new();
        let mut trunk = primitives::unit_cube();
        skin_foliage_mesh(&mut trunk);
        let mut bough = primitives::unit_cube();
        skin_foliage_mesh(&mut bough);
        let trunk_h = assets.insert_named("test_trunk", trunk);
        let bough_h = assets.insert_named("test_bough", bough);
        let mat_h = assets.insert_named("test_mat", MaterialAsset::default());

        let asm_h = assets.insert_named(
            "test_conifer_assembly",
            NaniteAssemblyAsset {
                name: "test_conifer_assembly".into(),
                parts: vec![
                    NaniteAssemblyPart {
                        name: "trunk".into(),
                        mesh: trunk_h,
                        material: mat_h,
                        is_foliage: false,
                        triangle_count: 12,
                    },
                    NaniteAssemblyPart {
                        name: "bough".into(),
                        mesh: bough_h,
                        material: mat_h,
                        is_foliage: true,
                        triangle_count: 12,
                    },
                ],
                placements: vec![
                    AssemblyPartPlacement {
                        part_index: 0,
                        local_transform: Mat4::IDENTITY,
                        bone_index: 0,
                        tint: [1.0; 4],
                    },
                    AssemblyPartPlacement {
                        part_index: 1,
                        local_transform: Mat4::from_translation(Vec3::new(1.5, 3.0, 0.0)),
                        bone_index: 2,
                        tint: [0.9, 1.0, 0.9, 1.0],
                    },
                    AssemblyPartPlacement {
                        part_index: 1,
                        local_transform: Mat4::from_translation(Vec3::new(-1.5, 3.5, 0.0)),
                        bone_index: 3,
                        tint: [0.95, 1.0, 0.95, 1.0],
                    },
                ],
                bounds_radius: 4.5,
            },
        );

        let mut world = World::new(StreamingConfig::default(), 4).expect("create world");
        let e0 = world
            .spawn(EntitySpawnDesc {
                name: "ZeroFlattenTree0".into(),
                world_position: DVec3::new(10.0, 0.0, 20.0),
                rotation: Quat::IDENTITY,
                scale: Vec3::splat(1.2),
                bounds_radius: 4.5,
                tags: EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::WIND_ANIMATED
                    | EntityTags::CLUSTER_LOD
                    | EntityTags::PERSISTENT,
                assembly: asm_h.id,
                ..Default::default()
            })
            .expect("spawn assembly 0");
        let e1 = world
            .spawn(EntitySpawnDesc {
                name: "ZeroFlattenTree1".into(),
                world_position: DVec3::new(25.0, 0.0, 40.0),
                rotation: Quat::from_rotation_y(1.0),
                scale: Vec3::ONE,
                bounds_radius: 4.5,
                tags: EntityTags::VISIBLE
                    | EntityTags::CAST_SHADOW
                    | EntityTags::WIND_ANIMATED
                    | EntityTags::CLUSTER_LOD
                    | EntityTags::PERSISTENT,
                assembly: asm_h.id,
                ..Default::default()
            })
            .expect("spawn assembly 1");

        // Zero flattened child entities, zero CPU bone_attachments!
        assert!(world.bone_attachments.is_empty());
        assert_eq!(world.assemblies().len(), 2);

        let cam = test_camera();
        let mut prev_models = HashMap::new();
        let snap = extract_snapshot(
            1,
            1.0 / 60.0,
            &world,
            &assets,
            cam,
            Mat4::IDENTITY,
            &mut prev_models,
            &HashMap::new(),
            &HashMap::new(),
            Some(0),
            Some((FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT) as u32),
            vec![Mat4::IDENTITY; FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT * 2],
            None,
        );
        assert_eq!(
            snap.items.len(),
            2,
            "2 assembly entities must emit 2 items (zero flattening!)"
        );
        for item in &snap.items {
            assert_eq!(item.assembly, asm_h.id);
            assert_ne!(item.skin_offset, u32::MAX);
            assert_eq!(item.skin_count as usize, FOLIAGE_BONE_COUNT);
            assert_eq!(
                (item.prev_skin_offset - item.skin_offset) as usize,
                FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT
            );
            assert!(item.motion_valid);
            assert!(item.bounds_radius >= 4.5);
        }

        // Rigid placements inherit their parent palette even without vertex weights.
        assets.insert_with_id(trunk_h.id, primitives::unit_cube());
        assets.insert_with_id(bough_h.id, primitives::unit_cube());
        let count = FOLIAGE_WIND_VARIANTS * FOLIAGE_BONE_COUNT;
        let rigid = extract_snapshot(
            2,
            1. / 60.,
            &world,
            &assets,
            test_camera(),
            Mat4::IDENTITY,
            &mut prev_models,
            &HashMap::new(),
            &HashMap::new(),
            Some(0),
            Some(count as u32),
            vec![Mat4::IDENTITY; count * 2],
            None,
        );
        assert_eq!(rigid.items.len(), 2);
        for item in &rigid.items {
            assert_eq!(item.skin_count as usize, FOLIAGE_BONE_COUNT);
            assert_eq!(item.prev_skin_offset, item.skin_offset + count as u32);
        }

        world.despawn(e0);
        world.despawn(e1);
        assert!(world.assemblies().is_empty());
    }
}
