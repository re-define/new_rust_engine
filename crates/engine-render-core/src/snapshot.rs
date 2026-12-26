use bytemuck::{Pod, Zeroable};
use engine_assets::{
    AssetRegistry, FOLIAGE_BONE_COUNT, FOLIAGE_WIND_VARIANTS, MaterialAsset, MeshAsset,
    ShadingModel,
};
use engine_core::{AssetHandle, AssetId, EntityId, EntityTags};
pub use engine_render_api::abi::{
    CAMERA_FLAG_RESET_HISTORY, CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart, GpuCamera,
    GpuDrawInstance, GpuFeedbackPacket, GpuInstancePatch, GpuLight, GpuMaterial, GpuMeshTableEntry,
    GpuPrevModel, GpuSkinVertex, GpuVertex, GpuVisFrameDesc, GpuVsmFrame,
    INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_MOTION_INVALID,
    INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_BACKFACE_CULLABLE, MESH_FLAG_INDEX_U16, PREV_MODEL_NONE,
    mat4_to_rows3, pack_oct_normal_snorm16x2, pack_skin_vertex, pack_unorm8x4,
};
pub use engine_render_api::atmosphere::{AtmosphereFrame, GpuAtmosphereParams, GpuStylizedParams};
use engine_world::{LightKind, World};
use glam::{DVec3, Mat4, Vec3};
use std::collections::HashMap;

// Single-source-of-truth compile-time size_of! + offset_of! verification against
// engine-shader-build/src/structs.rs (the exact same schema that emits engine_structs.slang).
include!(concat!(env!("OUT_DIR"), "/engine_struct_checks.rs"));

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
