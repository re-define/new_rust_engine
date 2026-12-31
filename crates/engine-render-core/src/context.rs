//! Feature systems share a read-only frame and emit GPU systems into a single graph.

mod buffers;
mod secondary;

pub use secondary::SecondaryRenderEncoder;

use crate::{
    ComputeBuffer, DemandSet, GpuSceneCache, GpuSystemGraph, RdgBufferId, RdgBufferUsage,
    RenderBlackboard, RenderConfig, RenderDemand, RenderSnapshot, demand,
    gpu_scene::DynamicFrameBuffers,
};
use anyhow::Result;
use engine_jobs::WorkerPool;
use engine_rhi::{PipelineHandle, RayTracingBackend};
use engine_rhi_vulkan::WorkerCommandPools;

/// Immutable render ECS access. Writes are declared on GPU systems.
pub struct RenderContext<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub config: &'a RenderConfig,
    pub gpu_scene: &'a GpuSceneCache,
    pub workers: &'a WorkerPool,
    pub(crate) cmd_pools: &'a WorkerCommandPools,
    pub(crate) frame_slot: usize,
    pub demands: &'a DemandSet,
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
    /// Track GPU-produced inputs per pass. The KHR pool audits host-written inputs once per frame.
    pub fn secondary_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        self.ray_hit_accesses(rdg, access);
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

    /// Full hit-material evaluation can sample page tables and the physical RVT
    /// atlases. Traversal-only and lighting-only passes do not consume these.
    pub fn secondary_surface_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        images: &mut Vec<crate::RdgImageAccess>,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        self.secondary_reads(rdg, access);
        self.gpu_scene.rvt_read_accesses(
            self.frame_slot,
            rdg,
            images,
            access,
            RdgBufferUsage::ComputeStorageRead,
        );
    }

    fn ray_hit_accesses(
        &self,
        rdg: &mut GpuSystemGraph,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        self.gpu_scene.world.rays.surface_reads(rdg, access);
        self.gpu_scene.material_reads(rdg, access);
        // Both full hits and alpha coverage fetch triangles through BDA.
        // Their atomic page touches must precede CopyGeomPageUsedBitsToHost.
        access.push((
            rdg.track_buffer(self.frame_buffers().geom_page_used_bits_buf.handle),
            RdgBufferUsage::ComputeAtomicOverlap,
        ));
    }

    pub fn shadow_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> u64 {
        let cutouts = self.gpu_scene.world.rays.cutouts;
        if cutouts != 0 {
            self.ray_hit_accesses(rdg, access);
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
        crate::assert_push_abi!([u64; 4] => crate::shaders::RESET_INDIRECT_COMP_PUSH_BYTES);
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
}

/// Collected once after instance and material sync, before choosing a ray backend.
/// Requests are additive and open via [`Self::request`]. No feature needs to know its peers.
pub struct RenderRequests<'a> {
    pub config: &'a RenderConfig,
    pub scene: &'a GpuSceneCache,
    pub(crate) rays: crate::config::RayDemand,
    pub(crate) demands: DemandSet,
}

impl RenderRequests<'_> {
    /// Register an open, extensible typed demand marker consumable via `RenderContext::has_demand`.
    pub fn request<D: RenderDemand>(&mut self) {
        self.demands.insert::<D>();
    }

    /// Check whether a typed demand marker has already been requested this frame.
    pub fn has<D: RenderDemand>(&self) -> bool {
        self.demands.contains::<D>()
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
        self.request::<demand::DiffuseExitanceDemand>();
    }

    /// The indirect provider can publish a hit distance and occlusion bias.
    /// Requesting this signal alone never forces a tracing mode or enables GI.
    pub fn diffuse_hit_guide(&mut self) {
        self.request::<demand::DiffuseHitGuideDemand>();
    }

    /// Ordered, depth-sliced lights for camera receivers, independent of
    /// secondary lighting and the visibility backend.
    pub fn camera_light_grid(&mut self) {
        self.request::<demand::CameraLightGridDemand>();
    }

    pub fn world_lights(&mut self) {
        self.request::<demand::WorldLightsDemand>();
    }

    pub fn occluder_revisions(&mut self) {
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
