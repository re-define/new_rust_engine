//! Backend-agnostic RHI allocation facade, viewport resizing, pipeline reload, and scene queries.

use super::*;

impl GpuSceneCache {
    /// Currently active viewport whose targets and temporal histories are bound for RDG recording.
    #[inline]
    pub fn active_viewport(&self) -> crate::ViewportId {
        self.viewport.id
    }

    /// Synchronize the active viewport's `FrameRenderTargets`, extent-dependent `FeatureStorage`,
    /// temporal histories, and native `Reconstruction` session to `display_extent`.
    /// Old GPU images and extent-scoped feature resources are retired safely on `retire_timeline`.
    pub fn resize_active_viewport(
        &mut self,
        display_extent: [u32; 2],
        transient_plan: Option<&crate::TransientLifetimePlan>,
        retire_timeline: u64,
    ) -> Result<bool> {
        let resized = self.viewport.resize_native(
            &self.shared.device,
            &self.shared.bindless,
            &self.shared.deletions,
            display_extent,
            transient_plan,
            retire_timeline,
        )?;
        if resized {
            self.shared
                .features
                .retire_extent_dependent(&self.shared.deletions, retire_timeline);
        }
        Ok(resized)
    }

    /// Retire all feature-owned pipeline bundles and pipeline pools safely behind `retire_timeline`
    /// so every render feature recompiles and re-initializes cleanly on the next frame.
    pub fn reload_pipelines(&mut self, retire_timeline: u64) {
        self.shared
            .features
            .retire_all(&self.shared.deletions, retire_timeline);
        self.viewport
            .features
            .retire_all(&self.shared.deletions, retire_timeline);
        self.shared
            .pipeline_registry
            .retire_all(&self.shared.deletions, retire_timeline);
        self.reset_view_histories();
    }

    /// A failed recording never ran its first-use clears. Preserve allocations from
    /// older submissions, but prevent any history lookup from accepting this view.
    /// Only call this before ownership of the packet passes to the RHI.
    pub fn discard_unsubmitted_view(&mut self) {
        let pool = self.viewport.targets.compute_buffers.get_mut().unwrap();
        CachedComputeBuffer::discard_unsubmitted(pool, self.viewport.targets.recording_attempt);
        self.reset_view_histories();
    }

    fn reset_view_histories(&mut self) {
        self.viewport.view_history = crate::history::ViewHistory::default();
        self.viewport.key_history = light_history::KeyHistory::default();
        self.viewport.reset_reconstruction = true;
    }

    /// Allocate a feature-owned GPU buffer through backend-agnostic [`engine_rhi::RhiDevice`].
    pub fn create_buffer(
        &self,
        class: MemoryClass,
        name: &str,
        size: u64,
        usage: BufferUsage,
        location: MemoryLocation,
    ) -> Result<crate::RenderBuffer> {
        self.shared
            .rhi
            .create_buffer(engine_rhi::RhiBufferDesc {
                name,
                size,
                usage,
                location,
                memory_class: class as u8,
            })
            .map(crate::RenderBuffer::from_rhi)
    }

    /// Backend-agnostic hardware capability summary (mesh shaders, ray tracing tiers, limits).
    #[inline]
    pub fn capabilities(&self) -> engine_rhi::DeviceCapabilities {
        self.shared.rhi.capabilities()
    }

    #[inline]
    pub fn supports_mesh_shader(&self) -> bool {
        self.shared.rhi.capabilities().mesh_shader
    }

    #[inline]
    pub fn supports_ray_queries(&self) -> bool {
        self.shared.rhi.capabilities().ray_tracing.ray_query
    }

    pub fn create_image_2d(
        &self,
        desc: engine_rhi::RhiImageDesc<'_>,
    ) -> Result<crate::RenderImage> {
        self.shared
            .rhi
            .create_image_2d(desc)
            .map(crate::RenderImage::from_rhi)
    }

    /// Publish an entire set of feature descriptors together.
    pub fn register_images(&self, bindings: &mut [engine_rhi::RhiImageBinding]) -> Result<()> {
        self.shared.rhi.register_images(bindings)
    }

    /// Submit one-shot synchronous initialization barriers and fills through the RHI.
    pub fn immediate_submit(
        &self,
        f: impl FnOnce(&dyn engine_rhi::ImmediateEncoder),
    ) -> Result<()> {
        let mut f = Some(f);
        self.shared.rhi.immediate_submit(&mut |enc| {
            if let Some(cb) = f.take() {
                cb(enc);
            }
        })
    }

    /// Current 1024m quantized persistent LWC scene origin shared by `GpuScene` and `RayScene`.
    #[inline]
    pub fn scene_origin(&self) -> glam::DVec3 {
        self.world.scene_origin
    }

    /// Total thread count required to scan both dynamic (`0..active_dyn_span`) and static
    /// (`active_static_low..MAX_INSTANCES`) partitions without scanning the unused middle gap.
    #[inline]
    pub fn active_dispatch_span(&self) -> u32 {
        self.world.active_dyn_span + (Self::MAX_INSTANCES as u32 - self.world.active_static_low)
    }

    /// True when the GPU cluster DAG / mesh-shader pipeline has active work this frame.
    #[inline]
    pub fn clusters_active(&self) -> bool {
        self.shared.device.supports_mesh_shader
            && self.world.active_dag_instance_count > 0
            && self.world.active_instance_count > 0
    }

    /// True when at least one registered DAG asset contains sparse 4×4×4 voxel bricks.
    #[inline]
    pub fn has_voxel_bricks(&self) -> bool {
        self.world.geom_streaming.has_voxel_bricks()
    }

    /// True when at least one active pooled material enables Nanite Tessellation.
    #[inline]
    pub fn has_tessellation(&self) -> bool {
        self.world.surfaces.has_tessellation()
    }

    /// The scatter and culling passes must use the exact capacity of the live allocation.
    pub fn hardware_brick_jobs(&self) -> usize {
        let fb = &self.slots.frame_bufs[0];
        if !self.has_voxel_bricks() || !fb.brick_outputs_allocated {
            return 0;
        }
        fb.brick_vis_pass1_buf.size as usize / size_of::<[u32; 4]>()
    }

    pub(crate) fn ensure_brick_output_buffers(
        &mut self,
        retire_tl: u64,
        requested: u32,
    ) -> Result<()> {
        anyhow::ensure!(
            (1..=Self::MAX_BRICK_JOBS).contains(&(requested as usize)),
            "invalid hardware brick capacity {requested}"
        );
        if !self.has_voxel_bricks() || self.hardware_brick_jobs() == requested as usize {
            return Ok(());
        }
        frame_buffers::DynamicFrameBuffers::allocate_brick_outputs(
            &self.shared.device,
            &self.shared.deletions,
            retire_tl,
            &mut self.slots.frame_bufs,
            requested,
        )
    }
}

impl From<&GpuBuffer> for crate::BufferRef {
    #[inline]
    fn from(buf: &GpuBuffer) -> Self {
        Self::new(buf.handle, buf.device_address)
    }
}

impl From<&Arc<GpuBuffer>> for crate::BufferRef {
    #[inline]
    fn from(buf: &Arc<GpuBuffer>) -> Self {
        Self::new(buf.handle, buf.device_address)
    }
}
