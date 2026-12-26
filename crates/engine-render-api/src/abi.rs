//! Pure-data GPU C-ABI structures, camera projection helpers, and shared packing routines.
//! Verified against Slang `-fvk-use-scalar-layout` at compile time via `engine-shader-build`.

use crate::layout::{VSM_PAGE_WIDTHS, feedback};
use bytemuck::{Pod, Zeroable};
pub use engine_assets::{GpuSkinVertex, GpuVertex, pack_oct_normal_snorm16x2, pack_skin_vertex};
pub use engine_gpu_abi::draw_flags::{
    CAMERA_FLAG_RESET_HISTORY, INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR,
    INST_FLAG_MOTION_INVALID, INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_BACKFACE_CULLABLE,
    MESH_FLAG_INDEX_U16, PREV_MODEL_NONE,
};
use glam::{DVec3, Mat4, Vec3, Vec4};

/// Minimum world bounding radius for Far Shadow Cascade casters (consistent across CPU & GPU).
pub const FAR_SHADOW_MIN_RADIUS_M: f32 = 5.0;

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

/// 48-byte dynamic-only previous-frame affine transform (`GpuPrevModel`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuPrevModel {
    pub row0: [f32; 4],
    pub row1: [f32; 4],
    pub row2: [f32; 4],
}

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

/// 864-byte Camera & celestial frame uniform buffer (BDA-addressed).
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuCamera {
    pub view: [[f32; 4]; 4],
    pub proj: [[f32; 4]; 4],
    pub view_proj: [[f32; 4]; 4],
    pub inv_view_proj: [[f32; 4]; 4],
    pub prev_view_proj: [[f32; 4]; 4],
    /// Receiver to key light, plus tangent of its angular radius.
    pub shadow_direction_radius: [f32; 4],
    pub shadow_view_proj_far: [[f32; 4]; 4],
    pub frustum_planes: [[f32; 4]; 6],
    pub camera_world_pos: [f32; 4],
    pub sun_dir_and_hour: [f32; 4],
    /// Display gain (stops), automatic key, adaptation range, reserved.
    pub camera_response: [f32; 4],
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
    /// Pointer to the immutable address table following this header.
    pub geom_root_table_bda: u64,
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
    pub surface_bda: u64,
    pub vis_frame_bda: u64,
    pub world_lights: u64,
    pub world_light_grid: u64,
    /// Integer 4 m world cell and small residual avoid loss of sub-metre keys.
    pub cache_anchor: [i32; 3],
    pub sky_revision: u32,
    pub cache_fraction: [f32; 3],
    pub surface_epoch: u32,
    pub primary_lights: u64,
    pub sky_sh: u64,
    pub previous_eye: [f32; 4],
    pub previous_jitter: [f32; 2],
    pub atmosphere_bda: u64,
    /// BDA of per-frame `GpuRvtVolumeTable` (`0` when the scene has no active RVT volumes).
    pub rvt_table_bda: u64,
    /// BDA of persistent UE6 `TessellationTable_Offsets` (`uint2[8192]`).
    pub tess_offsets_bda: u64,
    /// BDA of persistent UE6 `TessellationTable_VertsAndIndexes` (`uint[]`).
    pub tess_verts_indices_bda: u64,
    pub tess_pad: u64,
}

/// Cache-line aligned 64-byte physical light shared by all light kinds.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C, align(64))]
pub struct GpuLight {
    pub pos_and_range: [f32; 4],
    pub dir_and_type: [f32; 4],
    pub color_and_power: [f32; 4],
    pub shape_params: [f32; 4],
}

/// 240-byte scene-agnostic GPU material record pointing to Bindless/SVT texture slots + generic custom params.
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
    /// xy displacement bounds, zw exactly represented 16-bit halves of the voxel tag.
    pub displacement: [f32; 4],
    pub coat: [f32; 4],
    pub medium: [f32; 4],
    pub absorption: [f32; 3],
    pub revision: u32,
    pub parameter: [f32; 4],
    pub program: u64,
    pub texture_mask: u32,
    pub visibility_offset: u32,
    /// Nanite Tessellation parameters: `[magnitude, center, fade_px, pn_strength]`.
    pub tess_params: [f32; 4],
    /// Nanite Tessellation extra slots: `[disp_tex_slot, asuint(uv_scale), asuint(inv_dice_rate), mode_bits]`.
    pub tess_extra: [u32; 4],
}

/// 64-byte (1x L2 cache line) persistent `GpuOnly` Nanite Assembly Part transform record
/// (`AssemblyTransforms` SSBO), shared ONCE per unique `NaniteAssemblyAsset` across all GPU instances!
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
}

/// 96-byte persistent `GpuOnly` GPUScene Instance with native zero-flattening Nanite Assembly
/// slice indexing (`assembly_slice`), matching `GpuDrawInstance` in `shaders/common.slang`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct GpuDrawInstance {
    pub model_row0: [f32; 4],
    pub model_row1: [f32; 4],
    pub model_row2: [f32; 4],
    pub bounds_sphere: [f32; 4],
    pub tint_packed: u32,
    /// Low 16 bits: `mesh_idx` (`0..4095`), High 16 bits: `material_idx` (`0..1023`).
    pub mesh_and_material: u32,
    /// Low 16 bits: `prev_model_idx` (`PREV_MODEL_NONE` = `0xFFFF` for static),
    /// High 16 bits: stable `draw_group` (`0..12287`).
    pub prev_model_and_group: u32,
    pub skin_offset: u32,
    pub prev_skin_offset: u32,
    /// Low 16 bits hold instance flags (including `INST_FLAG_MOTION_INVALID` at bit 7),
    /// bits 16..24 hold `skin_count`, bits 24..32 hold HLOD `coverage`.
    pub flags_and_skin: u32,
    /// Low 16 bits: `assembly_transform_offset`, High 16 bits: `assembly_transform_count`.
    pub assembly_slice: u32,
    pub motion_key: u32,
}

impl GpuDrawInstance {
    #[inline]
    pub const fn pack_mesh_and_material(mesh_idx: u32, material_idx: u32) -> u32 {
        debug_assert!(mesh_idx <= 0xFFFF && material_idx <= 0xFFFF);
        (mesh_idx & 0xFFFF) | ((material_idx & 0xFFFF) << 16)
    }

    #[inline]
    pub const fn pack_prev_model_and_group(prev_model_idx: u32, draw_group: u32) -> u32 {
        debug_assert!(prev_model_idx <= 0xFFFF && draw_group <= 0xFFFF);
        (prev_model_idx & 0xFFFF) | ((draw_group & 0xFFFF) << 16)
    }

    #[inline]
    pub const fn pack_assembly_slice(offset: u32, count: u32) -> u32 {
        debug_assert!(offset <= 0xFFFF && count <= 0xFFFF);
        (offset & 0xFFFF) | ((count & 0xFFFF) << 16)
    }

    #[inline]
    pub const fn mesh_idx(self) -> u32 {
        self.mesh_and_material & 0xFFFF
    }

    #[inline]
    pub const fn material_idx(self) -> u32 {
        self.mesh_and_material >> 16
    }

    #[inline]
    pub const fn prev_model_idx(self) -> u32 {
        self.prev_model_and_group & 0xFFFF
    }

    #[inline]
    pub const fn draw_group(self) -> u32 {
        self.prev_model_and_group >> 16
    }

    #[inline]
    pub const fn assembly_transform_offset(self) -> u32 {
        self.assembly_slice & 0xFFFF
    }

    #[inline]
    pub const fn assembly_transform_count(self) -> u32 {
        self.assembly_slice >> 16
    }

    #[inline]
    pub const fn motion_invalid(self) -> bool {
        (self.flags_and_skin & INST_FLAG_MOTION_INVALID) != 0
    }
}

/// 100-byte tightly packed (zero dead padding) dirty patch record scattered into persistent
/// `GpuOnly` `instances_gpu_buf` by `gpu_scene_scatter.slang`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuInstancePatch {
    pub dst_slot: u32,
    pub inst: GpuDrawInstance,
}

/// 176-byte GPU Virtual Shadow Map (VSM) 5-Level Camera-Centered Clipmap Frame Descriptor
/// matching `GpuVsmFrame` in `shaders/common.slang`.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVsmFrame {
    pub world_to_sun: [[f32; 4]; 4],
    pub levels: [[i32; 4]; VSM_PAGE_WIDTHS.len()],
    pub limits: [u32; 4],
    pub view_center: [f32; 4],
}

/// Per-frame visibility, depth bounds, shading bins and material inputs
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
    pub nearest_depth_bda: u64,
}

/// The feedback slot is read after its GPU submission retires.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuFeedbackPacket {
    pub raw: [u32; feedback::WORD_COUNT],
}
impl Default for GpuFeedbackPacket {
    fn default() -> Self {
        Self::zeroed()
    }
}
const _: () = assert!(std::mem::size_of::<GpuFeedbackPacket>() == feedback::WORD_COUNT * 4);

impl GpuFeedbackPacket {
    pub fn shadow_jobs(&self) -> [u32; 4] {
        std::array::from_fn(|i| self.raw[feedback::SHADOW_DEMAND + i])
    }

    pub fn shadow_job_limits(&self) -> [u32; 2] {
        [
            self.raw[feedback::SHADOW_BRICK_LIMIT],
            self.raw[feedback::SHADOW_TRI_LIMIT],
        ]
    }

    pub fn shadow_pressure(&self) -> f32 {
        let [vb, fb, vt, ft] = self.shadow_jobs();
        let [bricks, tris] = self.shadow_job_limits();
        (vb.max(fb) as f32 / bricks.max(1) as f32).max(vt.max(ft) as f32 / tris.max(1) as f32)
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

    /// Displacement of a projected vertex in input pixels, with Y down.
    /// The added projection term is divided by clip.w = -view.z.
    pub fn projected_jitter_pixels(&self) -> [f32; 2] {
        [
            -self.jitter_ndc[0] * self.width as f32 * 0.5,
            -self.jitter_ndc[1] * self.height as f32 * 0.5,
        ]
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
}
