//! Classify visible pixels and dispatch one compact list per shader variant.
//! The shading model and pooled material identity survive dispatch unchanged.
mod pipelines;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_assets::ShadingModel;
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderSystem,
};
use engine_render_core::{RdgBufferId, RenderSystemGraph, SystemSpec as S};
pub use pipelines::MaterialPipelines;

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
pub struct MaterialResolvePush {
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

/// Callback building the indirect compute command for a registered material bin.
pub type MaterialBinCommandBuilder =
    fn(&RenderContext, &MaterialResolvePush, DispatchSize) -> Result<GpuCommand>;

/// Registration record describing a single pixel-bin shading pass.
#[derive(Clone, Copy)]
pub struct MaterialBinDesc {
    pub id: MaterialBinId,
    pub name: &'static str,
    pub build_command: MaterialBinCommandBuilder,
}

/// Dynamic registry of pixel-bin shading passes consumed by [`add_material_systems_with`].
#[derive(Clone)]
pub struct MaterialPassRegistry {
    bins: Vec<MaterialBinDesc>,
}

impl Default for MaterialPassRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl MaterialPassRegistry {
    pub fn empty() -> Self {
        Self { bins: Vec::new() }
    }

    pub fn builtin() -> Self {
        Self {
            bins: vec![
                MaterialBinDesc {
                    id: MaterialBinId::PBR,
                    name: "MaterialShadeBin_Pbr",
                    build_command: |env, pc, size| {
                        Ok(size.command(
                            MaterialPipelines::get(env)?.material_resolve_pbr,
                            pc,
                            false,
                        ))
                    },
                },
                MaterialBinDesc {
                    id: MaterialBinId::TOON,
                    name: "MaterialShadeBin_Toon",
                    build_command: |env, pc, size| {
                        Ok(size.command(
                            MaterialPipelines::get(env)?.material_resolve_toon,
                            pc,
                            false,
                        ))
                    },
                },
                MaterialBinDesc {
                    id: MaterialBinId::FOLIAGE,
                    name: "MaterialShadeBin_Foliage",
                    build_command: |env, pc, size| {
                        Ok(size.command(
                            MaterialPipelines::get(env)?.material_resolve_foliage,
                            pc,
                            false,
                        ))
                    },
                },
                MaterialBinDesc {
                    id: MaterialBinId::WATER,
                    name: "MaterialShadeBin_Water",
                    build_command: |env, pc, size| {
                        Ok(size.command(
                            MaterialPipelines::get(env)?.material_resolve_water,
                            pc,
                            false,
                        ))
                    },
                },
                MaterialBinDesc {
                    id: MaterialBinId::EMITTER,
                    name: "MaterialShadeBin_Emitter",
                    build_command: |env, pc, size| {
                        Ok(size.command(
                            MaterialPipelines::get(env)?.material_resolve_emitter,
                            pc,
                            false,
                        ))
                    },
                },
                MaterialBinDesc {
                    id: MaterialBinId::TERRAIN,
                    name: "MaterialShadeBin_Terrain",
                    build_command: |env, pc, size| {
                        Ok(size.command(
                            MaterialPipelines::get(env)?.material_resolve_terrain,
                            pc,
                            false,
                        ))
                    },
                },
                MaterialBinDesc {
                    id: MaterialBinId::PBR_EXTENDED,
                    name: "MaterialShadeBin_PbrExtended",
                    build_command: |env, pc, size| {
                        Ok(size.command(
                            MaterialPipelines::get(env)?.material_resolve_pbr_extended,
                            pc,
                            false,
                        ))
                    },
                },
            ],
        }
    }

    /// Register or replace a material bin shading pass.
    pub fn register(&mut self, desc: MaterialBinDesc) {
        if let Some(slot) = self.bins.iter_mut().find(|b| b.id == desc.id) {
            *slot = desc;
        } else {
            self.bins.push(desc);
        }
    }

    pub fn bins(&self) -> &[MaterialBinDesc] {
        &self.bins
    }
}

#[derive(Clone, Copy)]
pub enum MaterialStage {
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
    for &desc in registry.bins() {
        g.add(
            S::new(desc.name)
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
            Shade(desc),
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
        let fb = env.frame_buffers();
        let t = &scene.targets;
        let p = MaterialPipelines::get(env)?;
        let (width, height) = (t.width, t.height);
        let tiles_x = width.div_ceil(8);
        let tiles = [tiles_x, height.div_ceil(8), 1];
        let vis_frame_bda = fb.vis_frame_buf.device_address;
        let max_shaded_pixels = width * height;
        let meta = rdg.track_buffer(fb.mat_bin_meta_buf.handle);
        let mut images = Vec::new();
        let mut buffers = Vec::new();
        if matches!(self, Count | Shade(_)) {
            buffers.reserve(24);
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
                let size = DispatchSize::Indirect {
                    args_buffer,
                    args_offset: (desc.id.0 as u64) * 16,
                };
                (desc.name, (desc.build_command)(env, &pc, size)?)
            }
        };
        rdg.add_system(label, RdgQueue::Graphics, images, buffers, command, false);
        Ok(())
    }
}
