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
        let output = [display_extent[0].max(16), display_extent[1].max(16)];
        if output
            == [
                self.viewport.targets.display_width,
                self.viewport.targets.display_height,
            ]
        {
            return Ok(false);
        }
        // External reconstruction providers (e.g. DLSS) bind fixed NGX handles at init;
        // keep their negotiated internal/output extent instead of corrupting provider state.
        if !self.viewport.reconstruction.resize_native(output) {
            return Ok(false);
        }
        self.shared
            .features
            .retire_extent_dependent(&self.shared.deletions, retire_timeline);
        self.viewport
            .features
            .retire_extent_dependent(&self.shared.deletions, retire_timeline);
        let new_targets = FrameRenderTargets::new(
            Arc::clone(&self.shared.device),
            &self.shared.bindless,
            &self.viewport.reconstruction,
            transient_plan,
        )?;
        let old_targets = std::mem::replace(&mut self.viewport.targets, new_targets);
        old_targets.retire(
            &self.shared.bindless,
            &self.shared.deletions,
            retire_timeline,
        );
        self.viewport.view_history = crate::history::ViewHistory::default();
        self.viewport.key_history = light_history::KeyHistory::default();
        self.viewport.reset_reconstruction = true;
        Ok(true)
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

    #[allow(clippy::too_many_arguments)]
    pub fn create_image_2d(
        &self,
        class: MemoryClass,
        name: &str,
        width: u32,
        height: u32,
        format: Format,
        usage: ImageUsage,
        aspect: ImageAspect,
        mip_levels: u32,
    ) -> Result<crate::RenderImage> {
        self.shared
            .rhi
            .create_image_2d(engine_rhi::RhiImageDesc {
                name,
                width,
                height,
                format,
                usage,
                aspect,
                mip_levels,
                memory_class: class as u8,
            })
            .map(crate::RenderImage::from_rhi)
    }

    pub fn register_sampled_image(&self, image: &crate::RenderImage, layout: ImageLayout) -> u32 {
        self.shared.rhi.register_sampled_image(image.view(), layout)
    }

    pub fn register_storage_image(&self, image: &crate::RenderImage) -> u32 {
        self.shared.rhi.register_storage_image(image.view())
    }

    /// Submit one-shot synchronous initialization barriers/fills via backend-agnostic `RhiDevice`.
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

    /// Lazily allocate the persistent visibility brick output queues (~136 MiB) on first voxel
    /// asset registration so non-voxel scenes pay zero brick queue VRAM.
    pub(crate) fn ensure_brick_output_buffers(&mut self, retire_tl: u64) -> Result<()> {
        if !self.has_voxel_bricks() || self.slots.frame_bufs[0].brick_outputs_allocated {
            return Ok(());
        }
        frame_buffers::DynamicFrameBuffers::allocate_brick_outputs(
            &self.shared.device,
            &self.shared.deletions,
            retire_tl,
            &mut self.slots.frame_bufs,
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
