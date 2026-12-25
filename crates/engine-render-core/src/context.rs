//! Feature systems share a read-only frame and emit GPU systems into a single graph.
use crate::{
    BufferKey, ComputeBuffer, DemandSet, GpuSceneCache, GpuSystemGraph, HistorySignal,
    PixelHistory, RdgBufferId, RdgBufferUsage, RenderBlackboard, RenderConfig, RenderDemand,
    RenderSnapshot, demand,
    gpu_scene::{DrawBatch, DynamicFrameBuffers},
};
use anyhow::Result;
use engine_jobs::WorkerPool;
use engine_rhi::{
    BufferHandle, BufferUsage, CommandBufferHandle, Extent2D, Format, PipelineHandle,
    RayTracingBackend, RenderEncoder,
};
use engine_rhi_vulkan::{SecondaryRecorder, WorkerCommandPools};
use std::any::TypeId;
use std::collections::HashSet;

/// Immutable render ECS access. Writes are declared on GPU systems.
pub struct RenderContext<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub config: &'a RenderConfig,
    pub gpu_scene: &'a GpuSceneCache,
    pub workers: &'a WorkerPool,
    pub cmd_pools: &'a WorkerCommandPools,
    pub(crate) frame_slot: usize,
    pub lighting: LightingDemand,
    pub demands: DemandSet,
}

impl<'a> RenderContext<'a> {
    /// Active viewport currently bound for this RDG pass execution.
    #[inline]
    pub fn viewport(&self) -> crate::ViewportId {
        self.gpu_scene.active_viewport()
    }

    /// Query whether any active feature requested open demand type `D` during `request_resources`.
    #[inline]
    pub fn has_demand<D: RenderDemand>(&self) -> bool {
        self.demands.contains::<D>()
    }

    /// The scheduler selects one retired slot for all resources of this frame.
    pub fn frame_buffers(&self) -> &'a DynamicFrameBuffers {
        &self.gpu_scene.slots.frame_bufs[self.frame_slot]
    }

    /// Surface queries share the hit-table, material and lighting inputs.
    /// Track each BDA target even when only a small subset of rays hit it.
    pub fn secondary_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        self.gpu_scene.world.rays.surface_reads(rdg, access);
        self.gpu_scene.material_reads(rdg, access);
        let fb = self.frame_buffers();
        for buffer in [
            &fb.world_lights,
            &fb.world_light_grid,
            &fb.world_surface_buf,
            &fb.vis_frame_buf,
            &fb.lights_buf,
        ] {
            access.push((
                rdg.track_buffer(buffer.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
    }
    pub fn shadow_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> u64 {
        let cutouts = self.gpu_scene.world.rays.cutouts;
        if cutouts != 0 {
            self.gpu_scene.world.rays.surface_reads(rdg, access);
            self.gpu_scene.material_reads(rdg, access);
            access.push((
                rdg.track_buffer(self.frame_buffers().vis_frame_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        cutouts
    }
    /// Match the shader branch when no cloud field was generated this frame.
    pub fn read_clouds(&self, bb: &RenderBlackboard, images: &mut Vec<crate::RdgImageAccess>) {
        if self.config.clouds_enabled()
            && let Some(sky) = bb.get_custom::<crate::SkyResources>()
        {
            images.push(crate::RdgImageAccess::all(
                sky.cloud_field,
                crate::RdgUsage::ShaderSampledRead,
            ));
        }
    }

    /// Track the automatic exposure buffer as a compute read and return its BDA, or `0` when manual.
    pub fn read_exposure(
        &self,
        rdg: &mut GpuSystemGraph,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> Result<u64> {
        if self.config.options.exposure.automatic() {
            let exp = crate::ExposureState::get(self.gpu_scene)?;
            buffers.push((
                rdg.track_buffer(exp.buffer.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
            Ok(exp.buffer.device_address)
        } else {
            Ok(0)
        }
    }

    /// Zero the 16-byte indirect dispatch headers of 1..=4 work queues in a single
    /// 4-thread Compute pass, avoiding `COMPUTE -> TRANSFER -> COMPUTE` pipeline flushes.
    pub fn reset_indirect_queues(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        queue: crate::RdgQueue,
        queues: &[ComputeBuffer],
    ) -> Result<()> {
        debug_assert!(!queues.is_empty() && queues.len() <= 4);
        struct ResetIndirectPipeline(PipelineHandle);
        let pipe = self
            .gpu_scene
            .shared
            .features
            .get_or_init::<ResetIndirectPipeline>(|| {
                let handles = self
                    .gpu_scene
                    .shared
                    .pipeline_registry
                    .compile_compute_batch(
                        self.workers,
                        &[("reset_indirect", crate::shaders::RESET_INDIRECT_COMP)],
                    )?;
                Ok(ResetIndirectPipeline(handles[0]))
            })?
            .0;
        let mut addrs = [0u64; 4];
        let mut buffers = Vec::with_capacity(queues.len());
        for (i, q) in queues.iter().enumerate() {
            addrs[i] = q.address;
            buffers.push((q.id, RdgBufferUsage::ComputeStorageWrite));
        }
        rdg.add_system(
            name,
            queue,
            Vec::new(),
            buffers,
            crate::GpuCommand::compute(pipe, &addrs, [1, 1, 1]),
            false,
        );
        Ok(())
    }
    /// A uint4 trailer records the actual submitted frame, jitter and
    /// signal kind. Ping-pong parity alone does not imply valid history.
    fn pixel_history(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        names: [&'static str; 2],
        stride: u64,
    ) -> Result<PixelHistory> {
        let t = &self.gpu_scene.viewport.targets;
        let bytes = u64::from(t.width) * u64::from(t.height) * stride + 16;
        self.compute_history(rdg, signal, names, bytes)
    }

    /// Select a frame pair by submitted frame ID. The producer is responsible
    /// for stamping the signal and rejecting stale results on the GPU.
    fn compute_history(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        names: [&'static str; 2],
        bytes: u64,
    ) -> Result<PixelHistory> {
        let ping = self.snapshot.time.frame_id as usize & 1;
        let current = self.compute_buffer(rdg, names[ping], bytes)?;
        // Look up the previous allocation only. Allocating it on a cold
        // frame creates an uninitialized buffer which appears live on reuse.
        let previous = if self.gpu_scene.viewport.view_history.accepts(signal) {
            let mut pool = self
                .gpu_scene
                .viewport
                .targets
                .compute_buffers
                .lock()
                .unwrap();
            pool.get_mut(names[ping ^ 1])
                .filter(|b| b.buffer.size == bytes)
                .map(|b| {
                    b.last_used_frame = self.snapshot.time.frame_id;
                    ComputeBuffer {
                        id: rdg.import_graphics_compute(b.buffer.handle, false),
                        address: b.buffer.device_address,
                        fresh: false,
                    }
                })
        } else {
            None
        };
        Ok(PixelHistory { previous, current })
    }

    /// Lazily allocated for this render extent. Use only in compute passes
    /// submitted on Graphics. All modules sharing a name share the same buffer.
    fn compute_buffer(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.compute_allocation(rdg, name, bytes, false)
    }

    /// Strongly-typed persistent compute buffer enforcing element `TypeId` agreement across features.
    pub fn compute_buffer_typed<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        count: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.compute_buffer(rdg, key.name, count.saturating_mul(key.stride_bytes()))
    }

    /// Strongly-typed persistent compute buffer for composite header+payload layouts.
    pub fn compute_buffer_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.compute_buffer(rdg, key.name, bytes)
    }

    /// Strongly-typed single-frame transient scratch buffer backed by `TransientBufferPool`.
    pub fn transient_buffer_typed<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        count: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.transient_buffer_allocation(
            rdg,
            key.name,
            count.saturating_mul(key.stride_bytes()),
            false,
        )
    }

    /// Strongly-typed single-frame transient scratch buffer for composite header+payload layouts.
    pub fn transient_buffer_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.transient_buffer_allocation(rdg, key.name, bytes, false)
    }

    /// Strongly-typed single-frame indirect/work queue backed by `TransientBufferPool`.
    pub fn transient_queue_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        key: BufferKey<T>,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.verify_buffer_type(key.name, key.type_id())?;
        self.transient_buffer_allocation(rdg, key.name, bytes, true)
    }

    /// Strongly-typed ping-pong pixel history pair (`width * height * size_of::<T>() + 16`).
    pub fn pixel_history_typed<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        keys: [BufferKey<T>; 2],
    ) -> Result<PixelHistory> {
        self.verify_buffer_type(keys[0].name, keys[0].type_id())?;
        self.verify_buffer_type(keys[1].name, keys[1].type_id())?;
        self.pixel_history(
            rdg,
            signal,
            [keys[0].name, keys[1].name],
            keys[0].stride_bytes(),
        )
    }

    /// Strongly-typed ping-pong compute history pair for composite header+payload layouts.
    pub fn compute_history_bytes<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        keys: [BufferKey<T>; 2],
        bytes: u64,
    ) -> Result<PixelHistory> {
        self.verify_buffer_type(keys[0].name, keys[0].type_id())?;
        self.verify_buffer_type(keys[1].name, keys[1].type_id())?;
        self.compute_history(rdg, signal, [keys[0].name, keys[1].name], bytes)
    }

    /// Strongly-typed sparse ping-pong history cleared on first use or discontinuity.
    pub fn sparse_history_typed<T: 'static>(
        &self,
        rdg: &mut GpuSystemGraph,
        signal: HistorySignal,
        keys: [BufferKey<T>; 2],
        count: u64,
        init: &'static str,
    ) -> Result<PixelHistory> {
        let pair = self.compute_history_bytes(
            rdg,
            signal,
            keys,
            count.saturating_mul(keys[0].stride_bytes()),
        )?;
        if pair.current.fresh || pair.previous.is_none() {
            pair.current.clear(rdg, init);
        }
        Ok(pair)
    }

    fn verify_buffer_type(&self, name: &'static str, ty: TypeId) -> Result<()> {
        let mut types = self
            .gpu_scene
            .viewport
            .targets
            .compute_buffer_types
            .lock()
            .unwrap();
        let expected = *types.entry(name).or_insert(ty);
        anyhow::ensure!(
            expected == ty,
            "typed GPU buffer `{name}` accessed with mismatched element TypeId"
        );
        Ok(())
    }

    fn transient_buffer_allocation(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
        indirect: bool,
    ) -> Result<ComputeBuffer> {
        let mut usage = BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST;
        if indirect {
            usage |= BufferUsage::INDIRECT_BUFFER;
        }
        self.gpu_scene
            .viewport
            .targets
            .transient_buffers
            .lock()
            .unwrap()
            .acquire(&self.gpu_scene.shared.device, rdg, name, bytes, usage)
    }

    fn compute_allocation(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
        indirect: bool,
    ) -> Result<ComputeBuffer> {
        use crate::gpu_scene::CachedComputeBuffer;
        use std::collections::hash_map::Entry;
        let mut usage = BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST;
        if indirect {
            usage |= BufferUsage::INDIRECT_BUFFER;
        }
        let frame_id = self.snapshot.time.frame_id;
        let mut pool = self
            .gpu_scene
            .viewport
            .targets
            .compute_buffers
            .lock()
            .unwrap();
        let (buf, fresh) = match pool.entry(name) {
            Entry::Occupied(e) => {
                let entry = e.into_mut();
                if entry.buffer.size == bytes && entry.buffer.usage.contains(usage) {
                    entry.last_used_frame = frame_id;
                    (&entry.buffer, false)
                } else {
                    // Auto-reallocate cleanly when a config toggle changes buffer size or usage.
                    let replacement = engine_rhi_vulkan::GpuBuffer::new(
                        self.gpu_scene.shared.device.clone(),
                        engine_rhi_vulkan::MemoryClass::Compute,
                        name,
                        bytes,
                        usage,
                        engine_rhi_vulkan::MemoryLocation::GpuOnly,
                    )?;
                    let old = std::mem::replace(&mut entry.buffer, replacement);
                    entry.last_used_frame = frame_id;
                    let retire_tl = self
                        .gpu_scene
                        .shared
                        .device
                        .graphics_timeline_value
                        .load(std::sync::atomic::Ordering::Relaxed)
                        + engine_rhi_vulkan::MAX_FRAMES_IN_FLIGHT as u64;
                    self.gpu_scene.shared.deletions.push(retire_tl, old);
                    (&entry.buffer, true)
                }
            }
            Entry::Vacant(e) => {
                let inserted = e.insert(CachedComputeBuffer {
                    buffer: engine_rhi_vulkan::GpuBuffer::new(
                        self.gpu_scene.shared.device.clone(),
                        engine_rhi_vulkan::MemoryClass::Compute,
                        name,
                        bytes,
                        usage,
                        engine_rhi_vulkan::MemoryLocation::GpuOnly,
                    )?,
                    last_used_frame: frame_id,
                });
                (&inserted.buffer, true)
            }
        };
        let id = if fresh {
            rdg.track_buffer(buf.handle)
        } else {
            rdg.import_graphics_compute(
                buf.handle,
                buf.usage.contains(BufferUsage::INDIRECT_BUFFER),
            )
        };
        Ok(ComputeBuffer {
            id,
            address: buf.device_address,
            fresh,
        })
    }

    #[inline]
    pub fn frame_slot(&self) -> usize {
        self.frame_slot
    }

    pub fn begin_secondary(
        &self,
        worker: usize,
        depth_format: Format,
        extent: Extent2D,
    ) -> Result<SecondaryRenderEncoder<'_>> {
        self.begin_color_secondary(worker, &[], depth_format, extent)
    }

    pub fn begin_color_secondary(
        &self,
        worker: usize,
        color_formats: &[Format],
        depth_format: Format,
        extent: Extent2D,
    ) -> Result<SecondaryRenderEncoder<'_>> {
        let cmd = self.cmd_pools.acquire_secondary(worker, self.frame_slot)?;
        SecondaryRecorder::begin_dynamic_rendering(
            &self.gpu_scene.shared.device,
            &self.gpu_scene.shared.bindless,
            cmd,
            color_formats,
            depth_format,
            extent,
        )
        .map(SecondaryRenderEncoder)
    }

    /// Preserve draw order across workers. A failed chunk invalidates the entire pass.
    pub fn record_depth_batches(
        &self,
        batches: &[DrawBatch],
        format: Format,
        extent: Extent2D,
        pipeline: PipelineHandle,
        draw: impl Fn(&SecondaryRenderEncoder<'_>, &DrawBatch) + Sync,
    ) -> Result<Vec<CommandBufferHandle>> {
        self.record_depth_batches_with_pipeline(batches, format, extent, |_| pipeline, draw)
    }

    /// Preserve draw order across workers while selecting a per-batch graphics pipeline
    /// (e.g., single-sided `CullMode::Back` vs two-sided `CullMode::None`) with state-change dedup.
    pub fn record_depth_batches_with_pipeline(
        &self,
        batches: &[DrawBatch],
        format: Format,
        extent: Extent2D,
        pipeline_for: impl Fn(&DrawBatch) -> PipelineHandle + Sync,
        draw: impl Fn(&SecondaryRenderEncoder<'_>, &DrawBatch) + Sync,
    ) -> Result<Vec<CommandBufferHandle>> {
        self.workers.try_map_chunks_with_priority(
            engine_jobs::JobPriority::High,
            batches,
            |chunk, ctx| {
                let rec = self.begin_secondary(ctx.worker_index, format, extent)?;
                let mut bound = PipelineHandle::null();
                for batch in chunk {
                    let target = pipeline_for(batch);
                    if target != bound {
                        rec.bind_graphics_pipeline(target);
                        bound = target;
                    }
                    draw(&rec, batch);
                }
                rec.finish()
            },
        )
    }
}

/// Opaque secondary graphics command encoder returned by [`RenderContext::begin_secondary`]
/// and [`RenderContext::begin_color_secondary`]. Exposes only backend-agnostic
/// [`engine_rhi::RenderEncoder`] methods so `render-*` crates never observe Vulkan recorders.
pub struct SecondaryRenderEncoder<'a>(SecondaryRecorder<'a>);

impl SecondaryRenderEncoder<'_> {
    #[inline]
    pub fn finish(self) -> Result<CommandBufferHandle> {
        self.0.finish()
    }
}

impl engine_rhi::RenderEncoder for SecondaryRenderEncoder<'_> {
    #[inline]
    fn bind_graphics_pipeline(&self, pipeline: PipelineHandle) {
        self.0.bind_graphics_pipeline(pipeline);
    }
    #[inline]
    fn push_constants_bytes(&self, bytes: &[u8]) {
        self.0.push_constants_bytes(bytes);
    }
    #[inline]
    fn bind_index_buffer(
        &self,
        buffer: BufferHandle,
        offset: u64,
        index_type: engine_rhi::IndexType,
    ) {
        self.0.bind_index_buffer(buffer, offset, index_type);
    }
    #[inline]
    fn draw(
        &self,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    ) {
        self.0
            .draw(vertex_count, instance_count, first_vertex, first_instance);
    }
    #[inline]
    fn draw_indirect(
        &self,
        buffer: BufferHandle,
        offset: engine_rhi::DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.0.draw_indirect(buffer, offset, draw_count, stride);
    }
    #[inline]
    fn draw_indexed(
        &self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    ) {
        self.0.draw_indexed(
            index_count,
            instance_count,
            first_index,
            vertex_offset,
            first_instance,
        );
    }
    #[inline]
    fn draw_indexed_indirect(
        &self,
        buffer: BufferHandle,
        offset: engine_rhi::DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.0
            .draw_indexed_indirect(buffer, offset, draw_count, stride);
    }
    #[inline]
    fn draw_indexed_indirect_count(
        &self,
        buffer: BufferHandle,
        offset: engine_rhi::DeviceSize,
        count_buffer: BufferHandle,
        count_offset: engine_rhi::DeviceSize,
        max_draw_count: u32,
        stride: u32,
    ) {
        self.0.draw_indexed_indirect_count(
            buffer,
            offset,
            count_buffer,
            count_offset,
            max_draw_count,
            stride,
        );
    }
    #[inline]
    fn supports_draw_indirect_count(&self) -> bool {
        self.0.supports_draw_indirect_count()
    }
    #[inline]
    fn draw_mesh_tasks_indirect(
        &self,
        buffer: BufferHandle,
        offset: engine_rhi::DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.0
            .draw_mesh_tasks_indirect(buffer, offset, draw_count, stride);
    }
    #[inline]
    fn supports_mesh_tasks(&self) -> bool {
        self.0.supports_mesh_tasks()
    }
}

/// A revision consumer also needs the light grid that owns its revision words.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorldGridDemand {
    #[default]
    None,
    Lights,
    LightsAndOccluders,
}

/// Union of reads declared by active consumers. Providers check availability
/// separately, e.g. the directional cache needs hardware surface queries.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LightingDemand {
    pub camera_light_grid: bool,
    pub grid: WorldGridDemand,
    pub diffuse_exitance: bool,
    pub diffuse_hit_guide: bool,
    pub world: bool,
    pub directional: bool,
}

impl LightingDemand {
    fn include(&mut self, mode: crate::RadianceMode) {
        use crate::RadianceMode::*;
        self.world |= matches!(mode, Auto | World);
        self.directional |= matches!(mode, Auto | Directional);
    }
}

/// Collected once after instance and material sync, before choosing a ray backend.
/// Requests are additive and open via [`Self::request`]. No feature needs to know its peers.
pub struct RenderRequests<'a> {
    pub config: &'a RenderConfig,
    pub scene: &'a GpuSceneCache,
    pub(crate) rays: crate::config::RayDemand,
    pub(crate) lighting: LightingDemand,
    pub(crate) demands: HashSet<TypeId>,
}
impl RenderRequests<'_> {
    /// Register an open, extensible typed demand marker consumable via `RenderContext::has_demand`.
    pub fn request<D: RenderDemand>(&mut self) {
        self.demands.insert(TypeId::of::<D>());
    }

    /// Check whether a typed demand marker has already been requested this frame.
    pub fn has<D: RenderDemand>(&self) -> bool {
        self.demands.contains(&TypeId::of::<D>())
    }

    pub fn primary_shadows(&mut self) {
        self.rays.primary = true;
    }
    pub fn local_visibility(&mut self) {
        self.rays.local = true;
    }
    /// Returns whether hardware hits will be available. A required backend
    /// which is unavailable still fails during final demand resolution.
    pub fn surface_queries(&mut self) -> bool {
        self.rays.surface = true;
        self.scene.shared.device.supports_ray_queries()
            && self.config.options.rays != crate::SecondaryRays::Screen
    }
    pub fn diffuse_exitance(&mut self) {
        self.lighting.diffuse_exitance = true;
        self.request::<demand::DiffuseExitanceDemand>();
    }
    /// The indirect provider can publish a hit distance and occlusion bias.
    /// Requesting this signal alone never forces a tracing mode or enables GI.
    pub fn diffuse_hit_guide(&mut self) {
        self.lighting.diffuse_hit_guide = true;
        self.request::<demand::DiffuseHitGuideDemand>();
    }
    /// Ordered, depth-sliced lights for camera receivers, independent of
    /// secondary lighting and the visibility backend.
    pub fn camera_light_grid(&mut self) {
        self.lighting.camera_light_grid = true;
        self.request::<demand::CameraLightGridDemand>();
    }
    pub fn world_lights(&mut self) {
        self.lighting.grid = self.lighting.grid.max(WorldGridDemand::Lights);
        self.request::<demand::WorldLightsDemand>();
    }
    pub fn occluder_revisions(&mut self) {
        self.lighting.grid = WorldGridDemand::LightsAndOccluders;
        self.request::<demand::WorldLightsDemand>();
        self.request::<demand::OccluderRevisionsDemand>();
    }

    /// Request a shared lighting service, independent of producer registration
    /// order. Both caches require hit shading and local occluder revisions.
    pub fn lighting_cache(&mut self, mode: crate::RadianceMode) {
        if mode != crate::RadianceMode::Off {
            self.surface_queries();
            self.occluder_revisions();
            self.diffuse_exitance();
            self.lighting.include(mode);
            if matches!(mode, crate::RadianceMode::Auto | crate::RadianceMode::World) {
                self.request::<demand::WorldRadianceCacheDemand>();
            }
            if matches!(
                mode,
                crate::RadianceMode::Auto | crate::RadianceMode::Directional
            ) {
                self.request::<demand::DirectionalRadianceCacheDemand>();
            }
        }
    }
}

/// One replaceable render feature. A feature may produce multiple dispatches,
/// each with its own resource dependencies and queue preference.
pub trait RenderSystem: Send + Sync + 'static {
    fn is_enabled(&self, _env: &RenderContext) -> bool {
        true
    }
    /// Declare shared inputs for the selected configuration. Resource-dependent
    /// enable checks run later, after capability negotiation and TLAS creation.
    fn request_resources(&self, _requests: &mut RenderRequests<'_>) {}
    fn record(
        &self,
        env: &RenderContext,
        graph: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}
