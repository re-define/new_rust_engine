//! A screen trace and optional surface queries produce an independent specular
//! signal. The receiver only replaces the part of the sky that was actually hit.
use crate::pipelines::ReflectionsPipelines;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BlackboardSlot, ComputeBuffer, DispatchSize, GpuCommand, GpuSystemGraph,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage as Access,
    ReflectionCache, RenderBlackboard, RenderContext, RenderRequests, RenderSystem, SkyResources,
    SkySpecular, SpecularSignal, SurfaceMode, prod,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Push {
    camera: u64,
    visibility: u64,
    environment: u64,
    signal: u64,
    tlas: u64,
    bindings: u64,
    sky_sh: u64,
    cache: u64,
    directional: u64,
    previous: u64,
    current: u64,
    work: u64,
    hits: u64,
    lighting: u32,
    gbuf: u32,
    luts: u32,
    temporal: u32,
    output_motion: u32,
    width_height: u32,
}
engine_render_core::assert_push_abi!(Push =>
    crate::pipelines::shaders::REFLECTIONS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RESTIR_REFLECTIONS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_CLASSIFY_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_COMPOSITE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_TRACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_TRACE_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_TRACE_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RESTIR_REFLECTIONS_RT_TRACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RESTIR_REFLECTIONS_RT_TRACE_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RESTIR_REFLECTIONS_RT_TRACE_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_SHADE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_SHADE_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::REFLECTIONS_RT_SHADE_FIXED_COMP_PUSH_BYTES,
);

impl Push {
    // Both passes call loadReflSurface, including its BRDF energy test.
    // Classification runs before sky prefiltering and only uses the low half of luts.
    fn surface(
        env: &RenderContext,
        rdg: &GpuSystemGraph,
        bb: &RenderBlackboard,
        sky_slot: u32,
    ) -> Self {
        let scene = env.gpu_scene;
        let targets = &scene.viewport.targets;
        Self {
            camera: env.frame_buffers().camera_buf.device_address,
            visibility: targets.vis64_buf.device_address,
            gbuf: bb.gbuffer_slots(rdg),
            luts: engine_render_core::pack_u16_pair(scene.shared.lighting_luts.brdf, sky_slot),
            temporal: u32::from(scene.has_clearcoat()) << 1,
            width_height: engine_render_core::pack_u16_pair(targets.width, targets.height),
            ..Self::zeroed()
        }
    }
}

pub(crate) enum Reflections {
    Classify,
    Trace,
    Composite,
}
#[derive(Clone, Copy)]
struct ReflectionWorkState {
    signal: ComputeBuffer,
    work: ComputeBuffer,
    hits: ComputeBuffer,
}
impl BlackboardSlot for ReflectionWorkState {
    type Product = prod::ReflectionWork;
    type Value = Self;
}

impl RenderSystem for Reflections {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        match self {
            Self::Classify => crate::hybrid_tlas(env, env.config.options.reflections) != 0,
            Self::Trace | Self::Composite => env.config.options.reflections != SurfaceMode::Off,
        }
    }
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if matches!(self, Self::Trace)
            && r.config.options.reflections == SurfaceMode::Hybrid
            && r.surface_queries()
            && r.config.options.reflection_cache == ReflectionCache::Request
        {
            r.lighting_cache(r.config.options.radiance_cache);
        }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let pipes = ReflectionsPipelines::get(env)?;
        match self {
            Self::Classify => classify(env, rdg, bb, pipes.reflections_classify),
            Self::Trace => trace(env, rdg, bb, &pipes),
            Self::Composite => composite(env, rdg, bb, pipes.reflections_composite),
        }
    }
}

/// Compact reflective pixels on AsyncCompute without waiting for direct lighting.
fn classify(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    pipeline: engine_rhi::PipelineHandle,
) -> Result<()> {
    let scene = env.gpu_scene;
    let targets = &scene.viewport.targets;
    let (w, h) = (targets.width, targets.height);
    let pixels = u64::from(w) * u64::from(h);
    let groups = [w.div_ceil(8), h.div_ceil(8), 1];
    let signal =
        env.transient_buffer_typed(rdg, engine_render_core::buf::SPECULAR_SIGNAL, pixels)?;
    let work = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::REFLECTION_WORK,
        16 + pixels * 4,
    )?;
    let hits = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::REFLECTION_HITS,
        16 + pixels * engine_render_core::layout::lighting_stride::REFL_PENDING_HIT,
    )?;
    let pc = Push {
        signal: signal.address,
        work: work.address,
        hits: hits.address,
        temporal: u32::from(env.config.options.reflection_resampling)
            | (u32::from(scene.has_clearcoat()) << 1),
        ..Push::surface(env, rdg, bb, 0)
    };
    env.reset_indirect_queues(
        rdg,
        "ResetReflectionQueues",
        RdgQueue::AsyncCompute,
        &[work, hits],
    )?;
    let classify_images = vec![
        Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
        Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
    ];
    let mut classify_buffers = Vec::with_capacity(6);
    classify_buffers.extend(crate::surface_read_buffers(env, rdg));
    classify_buffers.extend([
        (signal.id, Buffer::ComputeStorageWrite),
        (work.id, Buffer::ComputeStorageReadWrite),
        (
            rdg.track_buffer(scene.world.material_table_buf.handle),
            Buffer::ComputeStorageRead,
        ),
    ]);
    rdg.add_system(
        "ReflectionClassify",
        RdgQueue::AsyncCompute,
        classify_images,
        classify_buffers,
        GpuCommand::compute(pipeline, &pc, groups),
        false,
    );
    bb.insert_slot::<ReflectionWorkState>(ReflectionWorkState { signal, work, hits });
    Ok(())
}

fn sampled_surfaces(bb: &RenderBlackboard, sky: SkyResources) -> Vec<Image> {
    let mut images = Vec::with_capacity(5);
    images.extend([
        Image::all(bb.resolved_lighting, Access::ShaderSampledRead),
        Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
        Image::all(bb.gbuf_albedo, Access::ShaderSampledRead),
        Image::all(sky.prefilter, Access::ShaderSampledRead),
    ]);
    images
}

fn trace(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    pipes: &ReflectionsPipelines,
) -> Result<()> {
    let scene = env.gpu_scene;
    let targets = &scene.viewport.targets;
    let pixels = u64::from(targets.width) * u64::from(targets.height);
    let paths = if env.config.options.reflection_resampling {
        Some(env.sparse_history_typed(
            rdg,
            engine_render_core::HistorySignal::Reflection,
            engine_render_core::buf::SPECULAR_PATH,
            pixels,
            "ResetSpecularPath",
        )?)
    } else {
        None
    };
    let tlas = crate::hybrid_tlas(env, env.config.options.reflections);
    let work_state = if tlas != 0 {
        Some(*bb.require_slot::<ReflectionWorkState>()?)
    } else {
        None
    };
    let signal = if let Some(ws) = work_state {
        ws.signal
    } else {
        env.transient_buffer_typed(rdg, engine_render_core::buf::SPECULAR_SIGNAL, pixels)?
    };
    bb.insert_slot::<SpecularSignal>(SpecularSignal {
        samples: signal,
        temporal: false,
        paths,
    });
    let env_specular = bb.require_slot::<SkySpecular>()?.0;
    let (cache, directional) =
        if tlas != 0 && env.config.options.reflection_cache != ReflectionCache::Off {
            (
                bb.slot::<engine_render_core::LightingCacheFrame>()
                    .map(|f| f.cache),
                bb.slot::<engine_render_core::DirectionalCache>()
                    .map(|f| f.0),
            )
        } else {
            (None, None)
        };
    let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
    let sky_slot = rdg.image_info(sky.prefilter).sampled_slot;
    let motion_slot = rdg.image_info(bb.motion_vectors).sampled_slot;
    let pc = Push {
        directional: directional.map_or(0, |b| b.address),
        cache: cache.map_or(0, |c| c.address),
        environment: env_specular.address,
        signal: signal.address,
        tlas,
        bindings: scene.world.rays.bindings,
        sky_sh: sky.sky_sh_bda,
        previous: paths.map_or(0, |p| p.previous_address()),
        current: paths.map_or(0, |p| p.current.address),
        work: work_state.map_or(0, |ws| ws.work.address),
        hits: work_state.map_or(0, |ws| ws.hits.address),
        lighting: rdg.image_info(bb.resolved_lighting).sampled_slot,
        output_motion: engine_render_core::pack_u16_pair(0, motion_slot),
        ..Push::surface(env, rdg, bb, sky_slot)
    };
    let inputs = TraceInputs {
        pc,
        sky,
        paths,
        env_specular,
        signal,
        cache,
        directional,
    };

    if let Some(work) = work_state {
        inputs.record_hybrid(env, rdg, bb, pipes, work);
    } else {
        inputs.record_screen(env, rdg, bb, pipes);
    }
    Ok(())
}

struct TraceInputs {
    pc: Push,
    sky: SkyResources,
    paths: Option<engine_render_core::PixelHistory>,
    env_specular: ComputeBuffer,
    signal: ComputeBuffer,
    cache: Option<ComputeBuffer>,
    directional: Option<ComputeBuffer>,
}

impl TraceInputs {
    fn record_screen(
        self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        pipes: &ReflectionsPipelines,
    ) {
        let targets = &env.gpu_scene.viewport.targets;
        let frame = env.frame_buffers();
        let groups = [targets.width.div_ceil(8), targets.height.div_ceil(8), 1];
        let mut images = sampled_surfaces(bb, self.sky);
        let mut buffers = Vec::with_capacity(10);
        buffers.extend(crate::surface_read_buffers(env, rdg));
        buffers.extend([
            (self.env_specular.id, Buffer::ComputeStorageRead),
            (self.signal.id, Buffer::ComputeStorageWrite),
            (
                rdg.track_buffer(env.gpu_scene.world.material_table_buf.handle),
                Buffer::ComputeStorageRead,
            ),
        ]);
        if let Some(paths) = self.paths {
            paths.declare(rdg, &mut buffers);
            images.push(Image::all(bb.motion_vectors, Access::ShaderSampledRead));
            buffers.push((
                rdg.track_buffer(frame.vis_frame_buf.handle),
                Buffer::ComputeStorageRead,
            ));
            buffers.push((
                rdg.track_buffer(frame.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ));
        }
        let (name, pipeline) = if self.paths.is_some() {
            ("ResampledScreenReflections", pipes.resampled_reflections)
        } else {
            ("ScreenReflections", pipes.reflections)
        };
        let cmd = GpuCommand::compute(pipeline, &self.pc, groups);
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
    }

    fn record_hybrid(
        self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        pipes: &ReflectionsPipelines,
        work_state: ReflectionWorkState,
    ) {
        debug_assert_eq!(self.signal.id, work_state.signal.id);
        self.record_hybrid_trace(env, rdg, bb, pipes, work_state);
        self.record_hybrid_shade(env, rdg, bb, pipes, work_state.hits);
    }

    // Stage 2: Trace compacted active rays (no hitSurfaceMotion / outgoingRadiance).
    fn record_hybrid_trace(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        pipes: &ReflectionsPipelines,
        work_state: ReflectionWorkState,
    ) {
        let frame = env.frame_buffers();
        let mut trace_images = sampled_surfaces(bb, self.sky);
        let mut trace_buffers = Vec::with_capacity(24);
        trace_buffers.extend(crate::surface_read_buffers(env, rdg));
        trace_buffers.extend([
            (self.env_specular.id, Buffer::ComputeStorageRead),
            (work_state.work.id, Buffer::ComputeStorageRead),
            (work_state.hits.id, Buffer::ComputeStorageReadWrite),
            (self.signal.id, Buffer::ComputeStorageReadWrite),
        ]);
        if let Some(paths) = self.paths {
            paths.declare(rdg, &mut trace_buffers);
            trace_images.push(Image::all(bb.motion_vectors, Access::ShaderSampledRead));
        }
        if let Some(dir_cache) = self.directional {
            trace_buffers.push((dir_cache.id, Buffer::ComputeStorageRead));
        }
        if self.paths.is_some() || self.directional.is_some() {
            trace_buffers.push((
                rdg.track_buffer(frame.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ));
        }
        env.secondary_reads(rdg, &mut trace_buffers);
        let resampled = self.paths.is_some();
        let trace_name = if resampled {
            "ResampledHybridReflections"
        } else {
            "HybridReflections"
        };
        let trace_pipe = pipes.select_rt_trace(resampled, &env.gpu_scene.world.rays);
        rdg.add_system(
            trace_name,
            RdgQueue::Graphics,
            trace_images,
            trace_buffers,
            DispatchSize::indirect(work_state.work.id).command(trace_pipe, &self.pc, true),
            false,
        );
    }

    // Stage 3: Shade compacted off-screen hardware hits.
    fn record_hybrid_shade(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        pipes: &ReflectionsPipelines,
        hits: ComputeBuffer,
    ) {
        let frame = env.frame_buffers();
        let mut shade_images = sampled_surfaces(bb, self.sky);
        env.read_clouds(bb, &mut shade_images);
        let mut shade_buffers = Vec::with_capacity(24);
        shade_buffers.extend(crate::surface_read_buffers(env, rdg));
        shade_buffers.extend([
            (
                rdg.track_buffer(frame.atmosphere_buf.handle),
                Buffer::ComputeStorageRead,
            ),
            (self.env_specular.id, Buffer::ComputeStorageRead),
            (hits.id, Buffer::ComputeStorageRead),
            (self.signal.id, Buffer::ComputeStorageReadWrite),
            (self.sky.sky_sh_id, Buffer::ComputeStorageRead),
        ]);
        if let Some(paths) = self.paths {
            shade_buffers.push((paths.current.id, Buffer::ComputeStorageReadWrite));
        }
        if let Some(world_cache) = self.cache {
            shade_buffers.push((world_cache.id, Buffer::ComputeStorageRead));
            shade_buffers.push((
                rdg.track_buffer(frame.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ));
        }
        env.secondary_reads(rdg, &mut shade_buffers);
        let shade_pipe = pipes.select_rt_shade(&env.gpu_scene.world.rays);
        rdg.add_system(
            "HybridReflectionsShade",
            RdgQueue::Graphics,
            shade_images,
            shade_buffers,
            DispatchSize::indirect(hits.id).command(shade_pipe, &self.pc, true),
            false,
        );
    }
}

/// Composite only needs the filtered signal and environment, never the trace queues or LUTs.
fn composite(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &RenderBlackboard,
    pipeline: engine_rhi::PipelineHandle,
) -> Result<()> {
    let targets = &env.gpu_scene.viewport.targets;
    let (w, h) = (targets.width, targets.height);
    let specular = bb.require_slot::<SpecularSignal>()?;
    let environment = bb.require_slot::<SkySpecular>()?.0;
    let pc = Push {
        environment: environment.address,
        signal: specular.samples.address,
        temporal: u32::from(specular.temporal),
        output_motion: engine_render_core::pack_u16_pair(
            rdg.image_info(bb.resolved_lighting).storage_slot,
            0,
        ),
        width_height: engine_render_core::pack_u16_pair(w, h),
        ..Push::zeroed()
    };
    rdg.add_system(
        "ReflectionComposite",
        RdgQueue::Graphics,
        vec![Image::all(
            bb.resolved_lighting,
            Access::ComputeStorageReadWrite,
        )],
        vec![
            (environment.id, Buffer::ComputeStorageRead),
            (specular.samples.id, Buffer::ComputeStorageRead),
        ],
        GpuCommand::compute(pipeline, &pc, [w.div_ceil(8), h.div_ceil(8), 1]),
        false,
    );
    Ok(())
}
