//! Classify visible pixels and dispatch one compact list per shader variant.
//! The shading model and pooled material identity survive dispatch unchanged.
mod pipelines;
mod registry;
mod rvt_bake;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DispatchSize, GpuCommand, GpuSystemGraph, GraphProduct, RdgBufferId, RdgBufferRange,
    RdgBufferUsage, RdgImageAccess, RdgImageId, RdgQueue, RdgUsage, RenderBlackboard,
    RenderContext, RenderSystem, RenderSystemGraph, SystemSpec as S, assert_push_abi, prod,
    track_visibility_lists,
};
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

struct MaterialClearStage;

impl RenderSystem for MaterialClearStage {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let fb = env.frame_buffers();
        let meta = rdg.track_buffer(fb.mat_bin_meta_buf.handle);
        rdg.fill_buffer("ClearMatBinMetaBuf", meta, 0);
        let feedback = rdg.track_buffer(fb.svt_feedback_buf.handle);
        rdg.fill_buffer("ClearSvtFeedback", feedback, 0);
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum MaterialStage {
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
        MaterialClearStage,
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

struct PassAccess {
    images: Vec<RdgImageAccess>,
    buffers: Vec<(RdgBufferId, RdgBufferUsage)>,
}

impl PassAccess {
    fn new(
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        image_cap: usize,
        buffer_cap: usize,
    ) -> Self {
        let mut buffers = Vec::with_capacity(buffer_cap);
        // Every compute entry dereferences the frame descriptor via its device address.
        buffers.push((
            rdg.track_buffer(env.frame_buffers().vis_frame_buf.handle),
            RdgBufferUsage::ComputeStorageRead,
        ));
        Self {
            images: Vec::with_capacity(image_cap),
            buffers,
        }
    }

    fn read_visibility(
        &mut self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        lists: impl IntoIterator<Item = RdgBufferId>,
    ) {
        let scene = env.gpu_scene;
        let fb = env.frame_buffers();
        self.buffers.extend(
            lists
                .into_iter()
                .map(|id| (id, RdgBufferUsage::ComputeStorageRead)),
        );
        self.buffers.extend(
            [
                fb.camera_buf.handle,
                scene.world.assembly_transforms_buf.handle,
                scene.world.instances_gpu_buf.handle,
            ]
            .map(|handle| (rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead)),
        );
    }

    fn submit(self, rdg: &mut GpuSystemGraph, label: &'static str, command: GpuCommand) {
        rdg.add_system(
            label,
            RdgQueue::Graphics,
            self.images,
            self.buffers,
            command,
            false,
        );
    }
}

fn gbuffer_targets(bb: &RenderBlackboard) -> [RdgImageId; 3] {
    [bb.gbuf_albedo, bb.gbuf_normal, bb.motion_vectors]
}

fn record_count(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    pipes: &MaterialPipelines,
    meta: RdgBufferId,
) {
    use RdgBufferUsage::*;
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let t = &scene.viewport.targets;
    let mut access = PassAccess::new(env, rdg, 3, 22);
    let targets = gbuffer_targets(bb);
    access
        .images
        .extend(targets.map(|id| RdgImageAccess::all(id, RdgUsage::ComputeStorageWrite)));
    let lists = track_visibility_lists(env, rdg, bb);
    access.read_visibility(env, rdg, lists);
    let pipeline = if env.config.geometry.raster_audit {
        access.buffers.push((
            rdg.track_buffer(fb.feedback_buf.handle),
            ComputeStorageReadWrite,
        ));
        // The audit variant reads the first word of each material program.
        scene.material_reads(rdg, &mut access.buffers);
        pipes.material_bin_count_audit
    } else {
        access.buffers.push((
            rdg.track_buffer(scene.world.material_table_buf.handle),
            ComputeStorageRead,
        ));
        pipes.material_bin_count
    };
    access.buffers.extend([
        (meta, ComputeStorageReadWrite),
        (
            rdg.track_buffer(t.shading_mask_buf.handle),
            ComputeStorageWrite,
        ),
    ]);
    let [out_albedo_u, out_normal_u, out_motion_u] =
        targets.map(|id| rdg.image_info(id).storage_slot);
    let tiles_x = t.width.div_ceil(8);
    let pc = MaterialBinPush {
        vis_frame_bda: fb.vis_frame_buf.device_address,
        width: t.width,
        height: t.height,
        out_albedo_u,
        out_normal_u,
        out_motion_u,
        tiles_x,
    };
    access.submit(
        rdg,
        "MaterialBinCountPass",
        GpuCommand::compute(pipeline, &pc, [tiles_x, t.height.div_ceil(8), 1]),
    );
}

fn record_reserve(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    pipes: &MaterialPipelines,
    meta: RdgBufferId,
) {
    use RdgBufferUsage::*;
    let fb = env.frame_buffers();
    let t = &env.gpu_scene.viewport.targets;
    let mut access = PassAccess::new(env, rdg, 0, 4);
    access.buffers.extend([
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
    let pc = MaterialReservePush {
        vis_frame_bda: fb.vis_frame_buf.device_address,
        max_shaded_pixels: t.width * t.height,
        _pad0: 0,
    };
    access.submit(
        rdg,
        "MaterialBinReservePass",
        GpuCommand::compute(pipes.material_bin_reserve, &pc, [1, 1, 1]),
    );
}

fn record_scatter(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    pipes: &MaterialPipelines,
    meta: RdgBufferId,
) {
    use RdgBufferUsage::*;
    let fb = env.frame_buffers();
    let t = &env.gpu_scene.viewport.targets;
    let mut access = PassAccess::new(env, rdg, 0, 4);
    access.buffers.extend([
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
    let tiles_x = t.width.div_ceil(8);
    let pc = MaterialBinScatterPush {
        vis_frame_bda: fb.vis_frame_buf.device_address,
        width: t.width,
        height: t.height,
        max_shaded_pixels: t.width * t.height,
        tiles_x,
    };
    access.submit(
        rdg,
        "MaterialBinScatterPass",
        GpuCommand::compute(
            pipes.material_bin_scatter,
            &pc,
            [tiles_x, t.height.div_ceil(8), 1],
        ),
    );
}

// All bins use the same scene and frame slot. Resolve the pooled material programs
// and RVT page tables once per viewport, keeping graph-local IDs on its blackboard.
struct ShadeBindings {
    sampled_images: Vec<RdgImageAccess>,
    buffers: Vec<RdgBufferRange>,
    args_buffer: RdgBufferId,
}

fn shade_bindings(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    meta: RdgBufferId,
    lists: impl IntoIterator<Item = RdgBufferId>,
) -> ShadeBindings {
    use RdgBufferUsage::*;
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let t = &scene.viewport.targets;
    let mut access = PassAccess::new(
        env,
        rdg,
        3 * scene.world.rvt.volume_count() as usize,
        32 + scene.pooled_program_count(),
    );
    access.read_visibility(env, rdg, lists);
    scene.material_reads(rdg, &mut access.buffers);
    access.buffers.extend(
        [
            fb.skins_gpu_buf.handle,
            fb.prev_models_buf.handle,
            fb.world_surface_buf.handle,
            scene.world.mesh_table_buf.handle,
        ]
        .map(|handle| (rdg.track_buffer(handle), ComputeStorageRead)),
    );
    scene.rvt_read_accesses(
        env.frame_slot(),
        rdg,
        &mut access.images,
        &mut access.buffers,
        ComputeStorageRead,
    );
    access
        .buffers
        .push((rdg.track_buffer(t.surface_buf.handle), ComputeAtomicOverlap));
    let args_buffer = rdg.track_buffer(fb.mat_args_buf.handle);
    access.buffers.extend([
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
    ShadeBindings {
        sampled_images: access.images,
        buffers: access
            .buffers
            .into_iter()
            .map(RdgBufferRange::from)
            .collect(),
        args_buffer,
    }
}

impl ShadeBindings {
    fn dispatch(&self, id: MaterialBinId) -> DispatchSize {
        // The shader reserves four words per bin. RDG tracks the first three as indirect args.
        DispatchSize::Indirect {
            args_buffer: self.args_buffer,
            args_offset: (id.0 * size_of::<[u32; 4]>()) as u64,
        }
    }

    fn submit(
        &self,
        rdg: &mut GpuSystemGraph,
        label: &'static str,
        targets: [RdgImageId; 3],
        command: GpuCommand,
    ) {
        let mut images = Vec::with_capacity(targets.len() + self.sampled_images.len());
        images.extend(targets.map(|id| RdgImageAccess::all(id, RdgUsage::ComputeStorageOverlap)));
        images.extend_from_slice(&self.sampled_images);
        rdg.add_system_ranged(
            label,
            RdgQueue::Graphics,
            images,
            self.buffers.clone(),
            command,
            false,
        );
    }
}

fn record_shade(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    pipes: &MaterialPipelines,
    meta: RdgBufferId,
    desc: MaterialBinDesc,
) -> Result<()> {
    let scene = env.gpu_scene;
    let fb = env.frame_buffers();
    let t = &scene.viewport.targets;
    let targets = gbuffer_targets(bb);
    let lists = track_visibility_lists(env, rdg, bb);
    let bindings = bb.get_or_insert_custom(|| shade_bindings(env, rdg, meta, lists));
    let [out_albedo_u, out_normal_u, out_motion_u] =
        targets.map(|id| rdg.image_info(id).storage_slot);
    let pc = MaterialResolvePush {
        vis_frame_bda: fb.vis_frame_buf.device_address,
        width: t.width,
        height: t.height,
        max_shaded_pixels: t.width * t.height,
        out_albedo_u,
        out_normal_u,
        out_motion_u,
        // Use the display pixel footprint for primary shading.
        // VT pressure and geometric visibility stay independent.
        gradient_scale: scene.viewport.reconstruction.gradient_scale(),
    };
    let command = desc.build_command(env, pipes, &pc, bindings.dispatch(desc.id))?;
    bindings.submit(rdg, desc.name, targets, command);
    Ok(())
}

impl RenderSystem for MaterialStage {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let meta = rdg.track_buffer(env.frame_buffers().mat_bin_meta_buf.handle);
        let pipes = MaterialPipelines::get(env)?;
        match *self {
            Count => record_count(env, rdg, bb, &pipes, meta),
            Reserve => record_reserve(env, rdg, &pipes, meta),
            Scatter => record_scatter(env, rdg, &pipes, meta),
            Shade(desc) => record_shade(env, rdg, bb, &pipes, meta, desc)?,
        }
        Ok(())
    }
}
