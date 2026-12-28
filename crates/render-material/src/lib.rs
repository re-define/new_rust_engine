//! Classify visible pixels and dispatch one compact list per shader variant.
//! The shading model and pooled material identity survive dispatch unchanged.
mod pipelines;
mod rvt_bake;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_assets::ShadingModel;
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};
use engine_render_core::{GraphProduct, RenderSystemGraph, SystemSpec as S, prod};
use engine_rhi::PipelineHandle;
use pipelines::{MaterialPipelines, shaders};
use engine_render_core::assert_push_abi;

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

/// Open material dispatch bin identifier.
/// A dispatch class is not a shading model: custom games/plugins can register new bin
/// descriptors and pipeline resolvers via [`MaterialPassRegistry`] without editing this crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MaterialBinId(pub usize);

impl MaterialBinId {
    pub const PBR: Self = Self(ShadingModel::PBR.id() as usize);
    pub const TOON: Self = Self(ShadingModel::TOON.id() as usize);
    pub const FOLIAGE: Self = Self(ShadingModel::FOLIAGE.id() as usize);
    pub const WATER: Self = Self(ShadingModel::WATER.id() as usize);
    pub const EMITTER: Self = Self(ShadingModel::EMITTER.id() as usize);
    pub const TERRAIN: Self = Self(ShadingModel::TERRAIN.id() as usize);
    pub const PBR_EXTENDED: Self = Self(engine_render_core::layout::MATERIAL_PBR_EXTENDED);
}

#[derive(Clone, Copy)]
enum MaterialBinPipeline {
    Builtin(fn(&MaterialPipelines) -> PipelineHandle),
    Custom(fn(&RenderContext) -> Result<PipelineHandle>),
}

/// Registration record describing a single pixel-bin shading pass.
#[derive(Clone, Copy)]
pub struct MaterialBinDesc {
    pub id: MaterialBinId,
    pub name: &'static str,
    pipeline: MaterialBinPipeline,
}

impl MaterialBinDesc {
    const fn builtin(
        id: MaterialBinId,
        name: &'static str,
        pipeline: fn(&MaterialPipelines) -> PipelineHandle,
    ) -> Self {
        Self {
            id,
            name,
            pipeline: MaterialBinPipeline::Builtin(pipeline),
        }
    }

    /// Create a custom external pixel-bin descriptor for a plugin-provided shading pass.
    pub const fn custom(
        id: MaterialBinId,
        name: &'static str,
        pipeline: fn(&RenderContext) -> Result<PipelineHandle>,
    ) -> Self {
        Self {
            id,
            name,
            pipeline: MaterialBinPipeline::Custom(pipeline),
        }
    }

    fn build_command(
        self,
        env: &RenderContext,
        pipes: &MaterialPipelines,
        pc: &MaterialResolvePush,
        size: DispatchSize,
    ) -> Result<GpuCommand> {
        let handle = match self.pipeline {
            MaterialBinPipeline::Builtin(f) => f(pipes),
            MaterialBinPipeline::Custom(f) => f(env)?,
        };
        Ok(size.command(handle, pc, false))
    }
}

/// Registry of pixel-bin shading passes consumed by [`add_material_systems_with`].
#[derive(Clone)]
pub struct MaterialPassRegistry {
    bins: Vec<MaterialBinDesc>,
}

impl MaterialPassRegistry {
    pub fn builtin() -> Self {
        Self {
            bins: vec![
                MaterialBinDesc::builtin(MaterialBinId::PBR, "MaterialShadeBin_Pbr", |p| {
                    p.material_resolve_pbr
                }),
                MaterialBinDesc::builtin(MaterialBinId::TOON, "MaterialShadeBin_Toon", |p| {
                    p.material_resolve_toon
                }),
                MaterialBinDesc::builtin(MaterialBinId::FOLIAGE, "MaterialShadeBin_Foliage", |p| {
                    p.material_resolve_foliage
                }),
                MaterialBinDesc::builtin(MaterialBinId::WATER, "MaterialShadeBin_Water", |p| {
                    p.material_resolve_water
                }),
                MaterialBinDesc::builtin(MaterialBinId::EMITTER, "MaterialShadeBin_Emitter", |p| {
                    p.material_resolve_emitter
                }),
                MaterialBinDesc::builtin(MaterialBinId::TERRAIN, "MaterialShadeBin_Terrain", |p| {
                    p.material_resolve_terrain
                }),
                MaterialBinDesc::builtin(
                    MaterialBinId::PBR_EXTENDED,
                    "MaterialShadeBin_PbrExtended",
                    |p| p.material_resolve_pbr_extended,
                ),
            ],
        }
    }

    /// Register or replace a shading bin descriptor by [`MaterialBinId`].
    pub fn register(&mut self, desc: MaterialBinDesc) {
        if let Some(existing) = self.bins.iter_mut().find(|b| b.id == desc.id) {
            *existing = desc;
        } else {
            self.bins.push(desc);
        }
    }

    pub fn bins(&self) -> &[MaterialBinDesc] {
        &self.bins
    }
}

#[derive(Clone, Copy)]
pub(crate) enum MaterialStage {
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
            .before(&["HardwareRaster", "TessClusters"])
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
        let mut buffers = Vec::new();
        if matches!(self, Count | Shade(_)) {
            buffers.reserve(24);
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
            buffers.push((
                rdg.track_buffer(scene.world.instances_gpu_buf.handle),
                ComputeStorageRead,
            ));
        }
        let (label, command) = match *self {
            Clear => unreachable!(),
            Count => {
                let pipeline = if env.config.geometry.raster_audit {
                    buffers.push((
                        rdg.track_buffer(fb.feedback_buf.handle),
                        ComputeStorageReadWrite,
                    ));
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
                        rdg.track_buffer(scene.world.material_table_buf.handle),
                        ComputeStorageRead,
                    ),
                    (
                        rdg.track_buffer(fb.vis_frame_buf.handle),
                        ComputeStorageRead,
                    ),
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
                        ComputeStorageReadWrite,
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
                scene.material_reads(rdg, &mut buffers);
                scene.rvt_read_accesses(
                    env.frame_slot(),
                    rdg,
                    &mut images,
                    &mut buffers,
                    ComputeStorageRead,
                );
                buffers.push((rdg.track_buffer(t.surface_buf.handle), ComputeAtomicOverlap));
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
