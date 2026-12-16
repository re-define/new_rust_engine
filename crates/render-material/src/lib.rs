//! Classify visible pixels, reserve per-model ranges, then dispatch each
//! shading model independently. The material table stays pooled across views.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_assets::ShadingModel;
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};
use engine_render_core::{RdgBufferId, RenderSystemGraph, SystemSpec as S};
use engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialBinPush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_shaded_pixels: u32,
    out_albedo_u: u32,
    out_normal_u: u32,
    out_motion_u: u32,
    tiles_x: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialBinPush>() == 40);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialBinScatterPush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_shaded_pixels: u32,
    tiles_x: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialBinScatterPush>() == 24);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialReservePush {
    vis_frame_bda: u64,
    max_shaded_pixels: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<MaterialReservePush>() == 16);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialResolvePush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_shaded_pixels: u32,
    out_albedo_u: u32,
    out_normal_u: u32,
    out_motion_u: u32,
    gradient_scale: [f32; 2],
}
const _: () = assert!(std::mem::size_of::<MaterialResolvePush>() == 40);

#[derive(Clone, Copy)]
pub enum MaterialStage {
    Clear,
    Count,
    Reserve,
    Scatter,
    Shade(ShadingModel),
}
use MaterialStage::*;

const MODELS: [ShadingModel; engine_render_core::layout::MATERIAL_BIN_COUNT] = [
    ShadingModel::Pbr,
    ShadingModel::Toon,
    ShadingModel::Foliage,
    ShadingModel::Water,
    ShadingModel::Emitter,
    ShadingModel::Terrain,
];
fn name(model: ShadingModel) -> &'static str {
    match model {
        ShadingModel::Pbr => "MaterialShadeBin_Pbr",
        ShadingModel::Toon => "MaterialShadeBin_Toon",
        ShadingModel::Foliage => "MaterialShadeBin_Foliage",
        ShadingModel::Water => "MaterialShadeBin_Water",
        ShadingModel::Emitter => "MaterialShadeBin_Emitter",
        ShadingModel::Terrain => "MaterialShadeBin_Terrain",
    }
}
pub fn add_material_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("MaterialClear").writes(&["BinMetadata", "SvtFeedback"]),
        Clear,
    );
    g.add(
        S::new("MaterialCount")
            .after(&["HiZFinal"])
            .reads(&["Visibility", "Instances", "Materials"])
            .writes(&["ShadingMask", "BinMetadata", "GBuffer", "MotionVectors"]),
        Count,
    );
    g.add(
        S::new("MaterialReserve").writes(&["BinMetadata", "BinArgs", "ClusterArgs"]),
        Reserve,
    );
    g.add(
        S::new("MaterialScatter")
            .reads(&["ShadingMask"])
            .writes(&["BinMetadata", "PixelList"]),
        Scatter,
    );
    for model in MODELS {
        g.add(
            S::new(name(model))
                .reads(&[
                    "Visibility",
                    "Instances",
                    "Materials",
                    "TexturePages",
                    "SkinBuffer",
                    "BinArgs",
                    "PixelList",
                    "BinMetadata",
                ])
                .writes(&["GBuffer", "MotionVectors", "SvtFeedback"]),
            Shade(model),
        );
    }
}

struct VisibilityInputs([RdgBufferId; 12]);
impl RenderSystem for MaterialStage {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use RdgBufferUsage::*;
        let scene = env.gpu_scene;
        let fb = &scene.frame_bufs[env.frame_slot % MAX_FRAMES_IN_FLIGHT];
        let t = &scene.targets;
        let p = &scene.pipelines;
        let (width, height) = (t.width, t.height);
        let tiles_x = width.div_ceil(8);
        let tiles = [tiles_x, height.div_ceil(8), 1];
        let vis_frame_bda = fb.vis_frame_buf.device_address;
        let max_shaded_pixels = width * height;
        let meta = rdg.track_buffer(fb.mat_bin_meta_buf.handle);
        let mut images = Vec::new();
        let mut buffers = Vec::new();
        if matches!(self, Count | Shade(_)) {
            buffers.reserve_exact(16);
            images.extend(
                [bb.gbuf_albedo, bb.gbuf_normal, bb.motion_vectors]
                    .map(|id| RdgImageAccess::all(id, RdgUsage::ComputeStorageWrite)),
            );
            // All bins consume the same visibility lists from both phases.
            let inputs = bb.get_or_insert_custom(|| {
                VisibilityInputs(
                    [
                        &t.vis64_buf,
                        &scene.instances_gpu_buf,
                        &fb.visible_main_buf,
                        &fb.visible_pass2_buf,
                        &fb.cluster_vis_pass1_buf,
                        &fb.cluster_vis_pass2_buf,
                        &fb.cluster_soft_tri_pass1_buf,
                        &fb.cluster_soft_tri_pass2_buf,
                        &fb.brick_vis_pass1_buf,
                        &fb.brick_vis_pass2_buf,
                        &fb.brick_soft_pass1_buf,
                        &fb.brick_soft_pass2_buf,
                    ]
                    .map(|b| rdg.track_buffer(b.handle)),
                )
            });
            buffers.extend(inputs.0.map(|id| (id, ComputeStorageRead)));
        }
        let (label, command) = match *self {
            Clear => {
                rdg.fill_buffer("ClearMatBinMetaBuf", meta, 0);
                let feedback = rdg.track_buffer(fb.svt_feedback_buf.handle);
                rdg.fill_buffer("ClearSvtFeedback", feedback, 0);
                return Ok(());
            }
            Count => {
                let pc = MaterialBinPush {
                    vis_frame_bda,
                    width,
                    height,
                    max_shaded_pixels,
                    out_albedo_u: rdg.image_info(bb.gbuf_albedo).storage_slot,
                    out_normal_u: rdg.image_info(bb.gbuf_normal).storage_slot,
                    out_motion_u: rdg.image_info(bb.motion_vectors).storage_slot,
                    tiles_x,
                    _pad0: 0,
                };
                buffers.extend([
                    (meta, ComputeStorageReadWrite),
                    (
                        rdg.track_buffer(t.shading_mask_buf.handle),
                        ComputeStorageWrite,
                    ),
                ]);
                (
                    "MaterialBinCountPass",
                    GpuCommand::Compute {
                        pipeline: p.material_bin_count,
                        push_constants: bytemuck::bytes_of(&pc).to_vec(),
                        groups: tiles,
                    },
                )
            }
            Reserve => {
                let pc = MaterialReservePush {
                    vis_frame_bda,
                    max_shaded_pixels,
                    _pad0: 0,
                };
                buffers.extend([
                    (meta, ComputeStorageReadWrite),
                    (
                        rdg.track_buffer(fb.mat_args_buf.handle),
                        ComputeStorageReadWrite,
                    ),
                    (
                        rdg.track_buffer(fb.cluster_args_buf.handle),
                        ComputeStorageReadWrite,
                    ),
                ]);
                (
                    "MaterialBinReservePass",
                    GpuCommand::Compute {
                        pipeline: p.material_bin_reserve,
                        push_constants: bytemuck::bytes_of(&pc).to_vec(),
                        groups: [1, 1, 1],
                    },
                )
            }
            Scatter => {
                let pc = MaterialBinScatterPush {
                    vis_frame_bda,
                    width,
                    height,
                    max_shaded_pixels,
                    tiles_x,
                };
                buffers.extend([
                    (
                        rdg.track_buffer(t.shading_mask_buf.handle),
                        ComputeStorageRead,
                    ),
                    (meta, ComputeStorageReadWrite),
                    (
                        rdg.track_buffer(t.mat_pixel_list_buf.handle),
                        ComputeStorageWrite,
                    ),
                ]);
                (
                    "MaterialBinScatterPass",
                    GpuCommand::Compute {
                        pipeline: p.material_bin_scatter,
                        push_constants: bytemuck::bytes_of(&pc).to_vec(),
                        groups: tiles,
                    },
                )
            }
            Shade(model) => {
                scene.material_reads(rdg, &mut buffers);
                buffers.push((rdg.track_buffer(t.surface_buf.handle), ComputeStorageWrite));
                let pc = MaterialResolvePush {
                    // Use the display pixel footprint for primary shading.
                    // VT pressure and geometric visibility stay independent.
                    gradient_scale: scene.reconstruction.gradient_scale(),
                    vis_frame_bda,
                    width,
                    height,
                    max_shaded_pixels,
                    out_albedo_u: rdg.image_info(bb.gbuf_albedo).storage_slot,
                    out_normal_u: rdg.image_info(bb.gbuf_normal).storage_slot,
                    out_motion_u: rdg.image_info(bb.motion_vectors).storage_slot,
                };
                let args_buffer = rdg.track_buffer(fb.mat_args_buf.handle);
                buffers.extend([
                    (args_buffer, ComputeStorageRead),
                    (meta, ComputeStorageRead),
                    (
                        rdg.track_buffer(t.mat_pixel_list_buf.handle),
                        ComputeStorageRead,
                    ),
                    (
                        rdg.track_buffer(fb.svt_feedback_buf.handle),
                        ComputeAtomicOverlap,
                    ),
                ]);
                (
                    name(model),
                    GpuCommand::ComputeIndirect {
                        pipeline: p.material_resolve_bins[model as usize],
                        push_constants: bytemuck::bytes_of(&pc).to_vec(),
                        args_buffer,
                        args_offset: (model as u64) * 16,
                    },
                )
            }
        };
        rdg.add_system(label, RdgQueue::Graphics, images, buffers, command, false);
        Ok(())
    }
}
