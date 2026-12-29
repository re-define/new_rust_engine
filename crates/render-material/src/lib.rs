//! Classify visible pixels and dispatch one compact list per shader variant.
//! The shading model and pooled material identity survive dispatch unchanged.
mod pipelines;
mod registry;
mod rvt_bake;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::assert_push_abi;
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};
use engine_render_core::{GraphProduct, RenderSystemGraph, SystemSpec as S, prod};
use pipelines::{MaterialPipelines, shaders};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialBinPush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    out_albedo_u: u32,
    out_normal_u: u32,
    out_motion_u: u32,
    tiles_x: u32,
}
assert_push_abi!(MaterialBinPush =>
    shaders::MATERIAL_BIN_COUNT_COMP_PUSH_BYTES,
    shaders::MATERIAL_BIN_COUNT_AUDIT_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialBinScatterPush {
    vis_frame_bda: u64,
    width: u32,
    height: u32,
    max_shaded_pixels: u32,
    tiles_x: u32,
}
assert_push_abi!(MaterialBinScatterPush => shaders::MATERIAL_BIN_SCATTER_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct MaterialReservePush {
    vis_frame_bda: u64,
    max_shaded_pixels: u32,
    _pad0: u32,
}
assert_push_abi!(MaterialReservePush => shaders::MATERIAL_BIN_RESERVE_COMP_PUSH_BYTES);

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
assert_push_abi!(MaterialResolvePush =>
    shaders::MATERIAL_RESOLVE_PBR_COMP_PUSH_BYTES,
    shaders::MATERIAL_RESOLVE_PBR_EXTENDED_COMP_PUSH_BYTES,
    shaders::MATERIAL_RESOLVE_TOON_COMP_PUSH_BYTES,
    shaders::MATERIAL_RESOLVE_FOLIAGE_COMP_PUSH_BYTES,
    shaders::MATERIAL_RESOLVE_WATER_COMP_PUSH_BYTES,
    shaders::MATERIAL_RESOLVE_EMITTER_COMP_PUSH_BYTES,
    shaders::MATERIAL_RESOLVE_TERRAIN_COMP_PUSH_BYTES,
);

pub use registry::{MaterialBinDesc, MaterialBinId, MaterialPassRegistry};

#[derive(Clone, Copy)]
enum MaterialStage {
    Clear,
    Count,
    Reserve,
    Scatter,
    Shade(MaterialBinDesc),
}
use MaterialStage::*;

pub fn add_material_systems(g: &mut RenderSystemGraph) {
    add_material_systems_with(g, &MaterialPassRegistry::builtin());
}

pub fn add_material_systems_with(g: &mut RenderSystemGraph, registry: &MaterialPassRegistry) {
    g.add(
        S::new("RvtBake")
            .after(&["InstancePatches"])
            .before(&["HardwareRaster", "SoftTriangles", "TessClusters"])
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::Materials::NAME,
                prod::TexturePages::NAME,
            ])
            .writes(&[prod::RvtPages::NAME]),
        rvt_bake::RvtBakeStage,
    );
    g.add(
        S::new("MaterialClear").writes(&[prod::BinMetadata::NAME, prod::SvtFeedback::NAME]),
        Clear,
    );
    g.add(
        S::new("MaterialCount")
            .after(&["HiZFinal"])
            .reads(&[
                prod::View::NAME,
                prod::Visibility::NAME,
                prod::Instances::NAME,
                prod::Materials::NAME,
            ])
            .writes(&[
                prod::ShadingMask::NAME,
                prod::BinMetadata::NAME,
                prod::GBuffer::NAME,
                prod::MotionVectors::NAME,
            ]),
        Count,
    );
    g.add(
        S::new("MaterialReserve").writes(&[
            prod::BinMetadata::NAME,
            prod::BinArgs::NAME,
            prod::ClusterArgs::NAME,
        ]),
        Reserve,
    );
    g.add(
        S::new("MaterialScatter")
            .reads(&[prod::ShadingMask::NAME])
            .writes(&[prod::BinMetadata::NAME, prod::PixelList::NAME]),
        Scatter,
    );
    for &desc in registry.bins() {
        g.add(
            S::new(desc.name)
                .reads(&[
                    prod::View::NAME,
                    prod::Visibility::NAME,
                    prod::Instances::NAME,
                    prod::Materials::NAME,
                    prod::TexturePages::NAME,
                    prod::RvtPages::NAME,
                    prod::SkinBuffer::NAME,
                    prod::BinArgs::NAME,
                    prod::PixelList::NAME,
                    prod::BinMetadata::NAME,
                ])
                .writes(&[
                    prod::GBuffer::NAME,
                    prod::MotionVectors::NAME,
                    prod::SvtFeedback::NAME,
                ]),
            Shade(desc),
        );
    }
}

impl MaterialStage {
    fn declare_bin_io(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
        images: &mut Vec<RdgImageAccess>,
        buffers: &mut Vec<(engine_render_core::RdgBufferId, RdgBufferUsage)>,
    ) {
        use RdgBufferUsage::*;
        let scene = env.gpu_scene;
        let fb = env.frame_buffers();
        let t = &scene.viewport.targets;
        if matches!(self, Count | Shade(_)) {
            let gbuf_usage = if matches!(self, Shade(_)) {
                RdgUsage::ComputeStorageOverlap
            } else {
                RdgUsage::ComputeStorageWrite
            };
            images.extend(
                [bb.gbuf_albedo, bb.gbuf_normal, bb.motion_vectors]
                    .map(|id| RdgImageAccess::all(id, gbuf_usage)),
            );
            // All bins consume the same visibility lists from both phases.
            let vis_lists = engine_render_core::track_visibility_lists(env, rdg, bb);
            buffers.extend(vis_lists.map(|id| (id, ComputeStorageRead)));
            buffers.extend(
                [
                    fb.camera_buf.handle,
                    scene.world.assembly_transforms_buf.handle,
                    scene.world.instances_gpu_buf.handle,
                ]
                .map(|handle| (rdg.track_buffer(handle), ComputeStorageRead)),
            );
        }
        if matches!(self, Count) {
            if env.config.geometry.raster_audit {
                buffers.push((
                    rdg.track_buffer(fb.feedback_buf.handle),
                    ComputeStorageReadWrite,
                ));
                // The audit variant reads the first word of each material program.
                scene.material_reads(rdg, buffers);
            } else {
                buffers.push((
                    rdg.track_buffer(scene.world.material_table_buf.handle),
                    ComputeStorageRead,
                ));
            }
        } else if matches!(self, Shade(_)) {
            scene.material_reads(rdg, buffers);
            buffers.extend(
                [
                    fb.skins_gpu_buf.handle,
                    fb.prev_models_buf.handle,
                    fb.world_surface_buf.handle,
                    scene.world.mesh_table_buf.handle,
                ]
                .map(|handle| (rdg.track_buffer(handle), ComputeStorageRead)),
            );
            scene.rvt_read_accesses(env.frame_slot(), rdg, images, buffers, ComputeStorageRead);
            buffers.push((rdg.track_buffer(t.surface_buf.handle), ComputeAtomicOverlap));
        }
    }
}

impl RenderSystem for MaterialStage {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use RdgBufferUsage::*;
        let scene = env.gpu_scene;
        let fb = env.frame_buffers();
        let meta = rdg.track_buffer(fb.mat_bin_meta_buf.handle);
        if matches!(self, Clear) {
            rdg.fill_buffer("ClearMatBinMetaBuf", meta, 0);
            let feedback = rdg.track_buffer(fb.svt_feedback_buf.handle);
            rdg.fill_buffer("ClearSvtFeedback", feedback, 0);
            return Ok(());
        }
        let t = &scene.viewport.targets;
        let p = MaterialPipelines::get(env)?;
        let (width, height) = (t.width, t.height);
        let tiles_x = width.div_ceil(8);
        let tiles = [tiles_x, height.div_ceil(8), 1];
        let vis_frame_bda = fb.vis_frame_buf.device_address;
        let max_shaded_pixels = width * height;
        let mut images = Vec::new();
        let mut buffers = Vec::with_capacity(match self {
            Shade(_) => 40,
            Count => 22,
            _ => 4,
        });
        // Every compute entry dereferences the frame descriptor via its device address.
        buffers.push((
            rdg.track_buffer(fb.vis_frame_buf.handle),
            ComputeStorageRead,
        ));
        self.declare_bin_io(env, rdg, bb, &mut images, &mut buffers);
        let (label, command) = match *self {
            Clear => unreachable!(),
            Count => {
                let pipeline = if env.config.geometry.raster_audit {
                    p.material_bin_count_audit
                } else {
                    p.material_bin_count
                };
                let pc = MaterialBinPush {
                    vis_frame_bda,
                    width,
                    height,
                    out_albedo_u: rdg.image_info(bb.gbuf_albedo).storage_slot,
                    out_normal_u: rdg.image_info(bb.gbuf_normal).storage_slot,
                    out_motion_u: rdg.image_info(bb.motion_vectors).storage_slot,
                    tiles_x,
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
                    GpuCommand::compute(pipeline, &pc, tiles),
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
                        ComputeStorageWrite,
                    ),
                    (
                        rdg.track_buffer(fb.cluster_args_buf.handle),
                        ComputeStorageReadWrite,
                    ),
                ]);
                (
                    "MaterialBinReservePass",
                    GpuCommand::compute(p.material_bin_reserve, &pc, [1, 1, 1]),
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
                    GpuCommand::compute(p.material_bin_scatter, &pc, tiles),
                )
            }
            Shade(desc) => {
                let pc = MaterialResolvePush {
                    // Use the display pixel footprint for primary shading.
                    // VT pressure and geometric visibility stay independent.
                    gradient_scale: scene.viewport.reconstruction.gradient_scale(),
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
                // RDG registers IndirectArgsRead from the command itself.
                let size = DispatchSize::Indirect {
                    args_buffer,
                    args_offset: (desc.id.0 as u64) * 16,
                };
                (desc.name, desc.build_command(env, &p, &pc, size)?)
            }
        };
        rdg.add_system(label, RdgQueue::Graphics, images, buffers, command, false);
        Ok(())
    }
}
