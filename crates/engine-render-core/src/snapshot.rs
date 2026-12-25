use crate::layout::feedback;
use bytemuck::{Pod, Zeroable};
use engine_assets::{
    AssetRegistry, FOLIAGE_BONE_COUNT, FOLIAGE_WIND_VARIANTS, MaterialAsset, MeshAsset,
    ShadingModel,
};
pub use engine_assets::{GpuSkinVertex, GpuVertex, pack_oct_normal_snorm16x2, pack_skin_vertex};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
use engine_world::{LightKind, World};
use glam::{DVec3, Mat4, Vec3, Vec4};
use std::collections::HashMap;

// Single-source-of-truth compile-time size_of! + offset_of! verification against
// engine-shader-build/src/structs.rs (the exact same schema that emits engine_structs.slang).
include!(concat!(env!("OUT_DIR"), "/engine_struct_checks.rs"));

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

pub use crate::layout::draw_flags::{
    CAMERA_FLAG_RESET_HISTORY, INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR,
    INST_FLAG_MOTION_INVALID, INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_BACKFACE_CULLABLE,
    MESH_FLAG_INDEX_U16, PREV_MODEL_NONE,
};

mod atmosphere;
pub(crate) use atmosphere::AtmosphereFrame;
pub use atmosphere::{GpuAtmosphereParams, GpuStylizedParams};

/// Minimum world bounding radius for Far Shadow Cascade casters (consistent across CPU & GPU!).
pub const FAR_SHADOW_MIN_RADIUS_M: f32 = 5.0;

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

/// Camera & celestial frame uniform buffer (BDA-addressed).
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
    pub moon_dir_and_wind: [f32; 4],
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

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct CameraPacket {
    pub camera: GpuCamera,
    pub root_addresses: [u64; crate::geometry_streaming::GEOM_ROOT_BANKS],
    pub stream_addresses: [u64; crate::geometry_streaming::GEOM_STREAM_BANKS],
}

/// Previous projection in current primary-light order. Local indices are
/// valid only against the immediately preceding visibility hash.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct GpuLightHistory {
    pub previous_index: u32,
    pub power_ratio: f32,
}
impl GpuLightHistory {
    const ABSENT: Self = Self {
        previous_index: u32::MAX,
        power_ratio: 0.,
    };
}
const _: () = assert!(std::mem::size_of::<GpuLightHistory>() == 8);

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

mod columns;
mod shadow;
pub(crate) use columns::RenderColumns;
pub use columns::{
    RenderBounds, RenderGeometry, RenderItem, RenderMotion, RenderSkin, RenderSurface,
    RenderTransform, RenderView,
};
pub(crate) use shadow::ShadowView;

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
    pub static_frame: crate::static_scene::StaticFrame,
    transient: RenderColumns,
    batches: Vec<RenderBatch>,
    instance_count: usize,
    pub lights: Vec<GpuLight>,
    pub secondary_lights: Vec<GpuLight>,
    pub light_entities: Vec<EntityId>,
    /// Proposal data. Never use old visibility as the shading result.
    pub(crate) light_history: Vec<GpuLightHistory>,
    /// Resident candidates and number rejected by the finite GPU light budget.
    pub light_load: [u32; 2],
    pub primary_shadow_light_idx: u32,
    pub skin_matrices: Vec<Mat4>,
    pub vfx: engine_vfx::VfxFramePacket,
    pub rvt: crate::virtual_texture::RvtFramePacket,
}
#[derive(Clone, Debug)]
enum RenderBatch {
    Shared(std::sync::Arc<RenderColumns>),
    Transient(std::ops::Range<usize>),
}

pub(crate) enum RenderBatchRef<'a> {
    Shared(&'a std::sync::Arc<RenderColumns>),
    Transient(&'a RenderColumns, std::ops::Range<usize>),
}

impl RenderScene {
    /// All GPU input rows, including blocks without entity handles.
    pub fn instance_count(&self) -> usize {
        self.instance_count + self.static_frame.row_count
    }
    pub fn entity_instance_count(&self) -> usize {
        self.instance_count
    }
    pub(crate) fn batch_refs(&self) -> impl Iterator<Item = RenderBatchRef<'_>> {
        self.batches.iter().map(|b| match b {
            RenderBatch::Shared(p) => RenderBatchRef::Shared(p),
            RenderBatch::Transient(r) => RenderBatchRef::Transient(&self.transient, r.clone()),
        })
    }
    pub fn instance_batches(&self) -> impl Iterator<Item = RenderView<'_>> {
        self.batches.iter().map(|b| match b {
            RenderBatch::Shared(p) => p.view(0..p.len()),
            RenderBatch::Transient(r) => self.transient.view(r.clone()),
        })
    }
    /// Entity-backed instances only. Static blocks are in static_frame.pages.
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
    skin_frame: Option<u64>,
    batches: Vec<RenderBatch>,
    lights: Vec<GpuLight>,
    secondary_lights: Vec<GpuLight>,
    light_entities: Vec<EntityId>,
    light_history: Vec<GpuLightHistory>,
}

impl RenderSnapshot {
    pub fn into_buffers(mut self) -> SnapshotBuffers {
        // Release page references now, even when the buffer pool stays idle.
        self.scene.batches.clear();
        SnapshotBuffers {
            items: self.scene.transient,
            skin: self.scene.skin_matrices,
            skin_frame: Some(self.time.frame_id),
            batches: self.scene.batches,
            lights: self.scene.lights,
            secondary_lights: self.scene.secondary_lights,
            light_entities: self.scene.light_entities,
            light_history: self.scene.light_history,
        }
    }
}

mod frame_column;
pub use frame_column::{FrameColumn, SkinSlices};
mod extract;
pub use extract::{ExtractionCache, RenderPageStats, RenderWorld, SnapshotInput};

// Coverage pairs have neither a graph nor a palette. Reuse their payloads.
// Four UNORM6 values per word are exact integers in f32, never NaN payloads.
fn coverage_payload(
    filter: engine_assets::CoverageProxy,
    parameter: &mut [f32; 4],
) -> ([f32; 4], [f32; 4]) {
    let mut values = [0.; 32];
    values[..27].copy_from_slice(&filter.open);
    values[27..30].copy_from_slice(&filter.color.map(f32::sqrt));
    values[30] = filter.roughness;
    values[31] = filter.metal;
    let mut packed = [0.; 8];
    for (word, group) in packed.iter_mut().zip(values.chunks_exact(4)) {
        let mut bits = 0u32;
        for (i, &x) in group.iter().enumerate() {
            bits |= ((x.clamp(0., 1.) * 63.).round() as u32) << (6 * i);
        }
        *word = bits as f32;
    }
    parameter.copy_from_slice(&packed[4..]);
    let [r, g, b] = filter.radiance;
    (
        [r, g, b, filter.pitch],
        [packed[0], packed[1], packed[2], packed[3]],
    )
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
    displacement_slot: u32,
) -> GpuMaterial {
    let shading_code = f32::from(mat.shading.id());
    // These two bits describe the encoding of `parameter`, not authored flags.
    let mut mat_flags = mat.flags.0
        & !(engine_assets::MaterialFlags::BASE_SCALE.0
            | engine_assets::MaterialFlags::COVERAGE_PAIR.0);
    if uv_lut_slot != u32::MAX {
        mat_flags |= engine_assets::MaterialFlags::UV_LUT.0;
    }
    let mut parameter = mat.parameter;
    let (custom_vec0, custom_vec1) = match (mat.coverage, mat.shading) {
        (Some(filter), ShadingModel::PBR | ShadingModel::EMITTER) if mat.program.is_none() => {
            mat_flags |= engine_assets::MaterialFlags::COVERAGE_PAIR.0;
            coverage_payload(filter, &mut parameter)
        }
        (_, ShadingModel::WATER) => (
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
        coat: [
            mat.layers.clearcoat,
            mat.layers.coat_roughness,
            mat.layers.anisotropy,
            mat.layers.ior,
        ],
        medium: [
            mat.layers.transmission,
            mat.layers.thickness,
            mat.layers.subsurface,
            if mat.layers.thin { 1. } else { 0. },
        ],
        absorption: mat.layers.absorption,
        revision: 0,
        parameter,
        program: 0,
        texture_mask: mat.program.as_ref().map_or(0, |p| p.texture_mask()),
        visibility_offset: mat.program.as_ref().map_or(0, |p| p.visibility_offset()),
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
                .max(if mat.shading == ShadingModel::WATER {
                    mat.water_wave_params[1].abs()
                } else {
                    0.
                }),
            mat.max_local_displacement.abs(),
            0.,
            0.,
        ],
        tess_params: [
            mat.max_local_displacement.abs(),
            mat.displacement_center.clamp(0.0, 1.0),
            mat.displacement_fade_px.max(0.0),
            mat.tessellation_pn_strength.clamp(0.0, 1.0),
        ],
        tess_extra: [
            displacement_slot,
            mat.displacement_uv_scale.max(1e-3).to_bits(),
            (1.0 / mat.tessellation_dice_rate.clamp(0.5, 16.0)).to_bits(),
            0,
        ],
    }
}

#[cfg(test)]
mod tests;
