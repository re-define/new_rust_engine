//! Feature systems share a read-only frame and emit GPU systems into a single graph.

use crate::blackboard::RenderBlackboard;
use crate::gpu_scene::{DrawBatch, GpuSceneCache};
use crate::rdg::GpuSystemGraph;
use crate::snapshot::{GpuAtmosphereParams, RenderSnapshot};
use anyhow::Result;
use engine_assets::GpuWorldSurfaceParams;
use engine_jobs::WorkerPool;
use engine_rhi_vulkan::{SecondaryRecorder, WorkerCommandPools, vk};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DenoiseMode {
    Off = 0,
    #[default]
    RelaxAtrous = 1,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ShadowMode {
    #[default]
    Auto,
    Mega,
    Vsm,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RayWind {
    #[default]
    Near,
    Static,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SecondaryRays {
    #[default]
    Auto,
    Mega,
    Screen,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LocalShadows {
    #[default]
    Auto,
    Mega,
    Contact,
    Off,
}
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RayDemand {
    pub primary: bool,
    pub local: bool,
    pub surface: bool,
}
impl RayDemand {
    pub fn any(self) -> bool {
        self.primary || self.local || self.surface
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DirectMode {
    #[default]
    Mega,
    MegaFull,
    Clustered,
}
impl DirectMode {
    pub fn sampled(self) -> bool {
        self != Self::Clustered
    }
    pub fn sample_stride(self) -> u32 {
        if self == Self::Mega { 2 } else { 1 }
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LightGuideMode {
    /// Guide the proposal with reprojection of last frame's screen tiles.
    #[default]
    Screen,
    /// Also fill gaps with recent measurements at the world receiver.
    World,
    /// Uniform prior for shadowed emitters. Still measure for the denoiser.
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IndirectMode {
    #[default]
    Gi12,
    Ibl,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RadianceMode {
    /// World surfaces and, on hardware ray queries, distant directional samples.
    #[default]
    Auto,
    /// Keep the surface cache only.
    World,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
/// The reflection and transmission passes choose their own source.
pub enum SurfaceMode {
    #[default]
    Hybrid,
    Screen,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CloudMode {
    Scene,
    #[default]
    Clear,
    Overcast,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FogMode {
    Scene,
    #[default]
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ParticleMode {
    Fireflies,
    Snow,
    #[default]
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PcgMode {
    Scatter,
    Grid,
    #[default]
    Off,
}

/// Optional importance resampling is independent of the image denoiser.
/// Inactive lighting paths never request a reservoir history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResamplingOptions {
    pub direct: bool,
    pub indirect: bool,
    pub reflection: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RenderOptions {
    pub exposure: crate::CameraExposure,
    pub shadow: ShadowMode,
    pub rays: SecondaryRays,
    pub ray_wind: RayWind,
    pub local_shadows: LocalShadows,
    pub direct: DirectMode,
    pub light_guide: LightGuideMode,
    pub restir: ResamplingOptions,
    pub reconstruction: crate::reconstruction::ReconstructionRequest,
    pub indirect: IndirectMode,
    pub reflections: SurfaceMode,
    pub transmission: SurfaceMode,
    pub clouds: CloudMode,
    pub fog: FogMode,
    pub radiance_cache: RadianceMode,
    pub denoise: DenoiseMode,
    pub particles: ParticleMode,
    pub pcg: PcgMode,
}
/// Runtime controls for testing culling and routing on the same scene and device.
/// Zero thresholds route that primitive type through the hardware path.
#[derive(Clone, Copy, Debug)]
pub struct GeometryTuning {
    pub instance_hierarchy: bool,
    pub instance_hiz: bool,
    pub node_hiz: bool,
    pub cluster_hiz: bool,
    /// Number of workgroups targeted before switching from two levels to one.
    pub expansion_groups: u32,
    pub software_triangle_px: f32,
    pub software_brick_px: f32,
}
impl Default for GeometryTuning {
    fn default() -> Self {
        Self {
            instance_hierarchy: true,
            instance_hiz: true,
            node_hiz: true,
            cluster_hiz: true,
            expansion_groups: 256,
            software_triangle_px: 16.,
            software_brick_px: Self::MAX_BRICK_PX,
        }
    }
}
impl GeometryTuning {
    pub const MAX_EXPANSION_GROUPS: u32 = crate::layout::DAG_ROW_GROUPS;
    pub const MAX_TRIANGLE_PX: f32 = 28.;
    pub const MAX_BRICK_PX: f32 = 14.;

    pub(crate) fn bits(self) -> u32 {
        use crate::layout::culling::*;
        (u32::from(self.instance_hierarchy) * HIERARCHY)
            | (u32::from(self.instance_hiz) * INSTANCE_HIZ)
            | (u32::from(self.node_hiz) * NODE_HIZ)
            | (u32::from(self.cluster_hiz) * CLUSTER_HIZ)
    }
}
#[derive(Clone, Copy, Debug)]
pub struct RenderConfig {
    pub geometry: GeometryTuning,
    pub options: RenderOptions,
    pub enable_shadows: bool,
    /// Build diagnostic nodes, edges and queue assignments only for selected frames.
    pub capture_graph: bool,
    /// Include raw visibility words in synchronous frame readback for culling audits.
    pub capture_visibility: bool,
    /// Optional diagnostic threshold on live device-local bytes. Zero disables it.
    pub gpu_memory_budget_bytes: u64,
    pub page_budgets: crate::PageBudgets,
    pub enable_taa: bool,
    pub taa_blend: f32,
    /// Scene-authored generic Atmosphere & Volumetric Fog parameter collection.
    pub atmosphere: GpuAtmosphereParams,
    /// Scene-authored generic World Surface Parameter Collection (triplanar terrain layers,
    /// top-coat deposition, and global wetness).
    pub world_surface: GpuWorldSurfaceParams,
}

impl RenderConfig {
    /// Reconstruct the sparse irradiance field before composing it into HDR.
    /// Probe noise has a tile-sized footprint, unlike per-pixel ray samples.
    pub fn integrate_probes(&self) -> bool {
        self.options.denoise != DenoiseMode::Off
    }

    /// A joint provider replaces the per-pixel direct, shadow, reflection
    /// and final image denoisers. Probe integration remains independent.
    pub fn denoiser(&self) -> DenoiseMode {
        if self.options.reconstruction.mode
            == crate::reconstruction::ReconstructionMode::RayReconstruction
        {
            DenoiseMode::Off
        } else {
            self.options.denoise
        }
    }
    /// Even a full light list samples points on finite area emitters.
    pub fn filter_direct_samples(&self) -> bool {
        self.denoiser() != DenoiseMode::Off
            && (self.options.direct.sampled() || self.local_shadows_enabled())
    }
    pub fn uses_world_cache(&self) -> bool {
        self.options.indirect == IndirectMode::Gi12
            && self.options.radiance_cache != RadianceMode::Off
    }
    pub fn shadows_enabled(&self) -> bool {
        self.enable_shadows && self.options.shadow != ShadowMode::Off
    }
    pub fn local_shadows_enabled(&self) -> bool {
        self.shadows_enabled() && self.options.local_shadows != LocalShadows::Off
    }
    pub(crate) fn ray_demand(&self, supported: bool, requested: RayDemand) -> Result<RayDemand> {
        let primary = self.use_ray_scene(supported, requested.primary)?;
        let local = requested.local
            && self.local_shadows_enabled()
            && match self.options.local_shadows {
                LocalShadows::Auto => {
                    supported
                        && !matches!(self.options.shadow, ShadowMode::Vsm)
                        && self.page_budgets.shadow_job_limit == u32::MAX
                }
                LocalShadows::Mega => true,
                LocalShadows::Contact | LocalShadows::Off => false,
            };
        let surface = requested.surface
            && match self.options.rays {
                SecondaryRays::Auto => supported,
                SecondaryRays::Mega => true,
                SecondaryRays::Screen => false,
            };
        anyhow::ensure!(
            supported || !(local || surface),
            "requested MegaGeometry visibility or surface queries require NV clusters and ray queries"
        );
        Ok(RayDemand {
            primary,
            local,
            surface,
        })
    }
    pub fn use_ray_scene(&self, supported: bool, requested: bool) -> Result<bool> {
        if !self.shadows_enabled() || !requested {
            return Ok(false);
        }
        match self.options.shadow {
            ShadowMode::Auto => Ok(supported && self.page_budgets.shadow_job_limit == u32::MAX),
            ShadowMode::Vsm | ShadowMode::Off => Ok(false),
            ShadowMode::Mega => {
                anyhow::ensure!(
                    supported,
                    "MegaGeometry requires VK_NV_cluster_acceleration_structure and KHR ray queries"
                );
                Ok(true)
            }
        }
    }
}
impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            enable_shadows: true,
            geometry: Default::default(),
            capture_graph: false,
            capture_visibility: false,
            options: Default::default(),
            gpu_memory_budget_bytes: 0,
            page_budgets: crate::PageBudgets::default(),
            enable_taa: true,
            taa_blend: 0.16,
            atmosphere: GpuAtmosphereParams::default(),
            world_surface: GpuWorldSurfaceParams::default(),
        }
    }
}

/// Immutable render ECS access. Writes are declared on GPU systems.
pub struct RenderContext<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub config: &'a RenderConfig,
    pub gpu_scene: &'a GpuSceneCache,
    pub workers: &'a WorkerPool,
    pub cmd_pools: &'a WorkerCommandPools,
    pub frame_slot: usize,
}

#[derive(Clone, Copy)]
pub struct ComputeBuffer {
    pub id: crate::RdgBufferId,
    pub address: u64,
    pub fresh: bool,
}
/// RGB9E5 environment specular at the receiver. Kept out of the diffuse filter.
#[derive(Clone, Copy)]
pub struct SkySpecular(pub ComputeBuffer);

#[derive(Clone, Copy)]
pub struct FilteredShadow(pub ComputeBuffer);
#[derive(Clone, Copy)]
pub struct StochasticDirect {
    pub samples: ComputeBuffer,
    /// Pixel spacing of independent proposals. Set by the producer so a
    /// replacement lighting system can use the same filter.
    pub sample_stride: u32,
    /// Optional screen observations for history validation.
    pub visibility: Option<PixelHistory>,
}
/// Optional per-pixel diffuse guide, packed as two half floats.
/// X is the effective first-hit distance in meters (65504 for none).
/// Y is an occlusion-change response in [0, 1], independent of vendor.
#[derive(Clone, Copy)]
pub struct DiffuseSignal(pub ComputeBuffer);

#[derive(Clone, Copy)]
pub struct SpecularSignal {
    pub samples: ComputeBuffer,
    /// Raw trace uses uint2. Reconstructed samples add a uint2 surface guide.
    pub temporal: bool,
    /// Optional 32-byte paths including each measured ray direction. The
    /// temporal pass can verify endpoints when rays differ from a mirror.
    pub paths: Option<PixelHistory>,
}

#[derive(Clone, Copy)]
pub struct PixelHistory {
    pub previous: ComputeBuffer,
    pub current: ComputeBuffer,
}
impl PixelHistory {
    pub fn previous_address(&self) -> u64 {
        if self.previous.fresh {
            0
        } else {
            self.previous.address
        }
    }
    pub fn declare(
        &self,
        rdg: &mut GpuSystemGraph,
        buffers: &mut Vec<(crate::RdgBufferId, crate::RdgBufferUsage)>,
    ) {
        use crate::RdgBufferUsage as Access;
        if !self.previous.fresh {
            buffers.push((self.previous.id, Access::ComputeStorageRead));
        }
        buffers.push((self.current.id, Access::ComputeStorageWrite));
        rdg.mark_external_buffer_output(self.current.id);
    }
}

/// Read-only handle published after the world-space light update.
/// The directory, geometry and lighting records share one GPU allocation.
#[derive(Clone, Copy)]
pub struct LightingCacheFrame {
    pub cache: ComputeBuffer,
}

/// Available only when directional probes have finished updating.
#[derive(Clone, Copy)]
pub struct DirectionalCache(pub ComputeBuffer);

impl ComputeBuffer {
    pub fn clear(&self, rdg: &mut GpuSystemGraph, pass: &'static str) {
        rdg.fill_buffer(pass, self.id, 0);
    }
}
impl RenderContext<'_> {
    /// Match the shader branch when no cloud field was generated this frame.
    pub fn read_clouds(&self, bb: &RenderBlackboard, images: &mut Vec<crate::RdgImageAccess>) {
        if self.config.clouds_enabled() {
            images.push(crate::RdgImageAccess::all(
                bb.cloud_field,
                crate::RdgUsage::ShaderSampledRead,
            ));
        }
    }
    /// A uint4 trailer records the actual submitted frame, jitter and
    /// signal kind. Ping-pong parity alone does not imply valid history.
    pub fn pixel_history(
        &self,
        rdg: &mut GpuSystemGraph,
        names: [&'static str; 2],
        stride: u64,
    ) -> Result<PixelHistory> {
        let t = &self.gpu_scene.targets;
        let bytes = u64::from(t.width) * u64::from(t.height) * stride + 16;
        self.compute_history(rdg, names, bytes)
    }

    /// Select a frame pair by submitted frame ID. The producer is responsible
    /// for stamping the signal and rejecting stale results on the GPU.
    pub fn compute_history(
        &self,
        rdg: &mut GpuSystemGraph,
        names: [&'static str; 2],
        bytes: u64,
    ) -> Result<PixelHistory> {
        let ping = self.snapshot.time.frame_id as usize & 1;
        let previous = self.compute_buffer(rdg, names[ping ^ 1], bytes)?;
        let current = self.compute_buffer(rdg, names[ping], bytes)?;
        Ok(PixelHistory { previous, current })
    }

    /// Sparse producers only write selected records. Initialize both ping-pong
    /// buffers on first use; a frame stamp in each record rejects missed frames.
    pub fn sparse_history(
        &self,
        rdg: &mut GpuSystemGraph,
        names: [&'static str; 2],
        bytes: u64,
        init: [&'static str; 2],
    ) -> Result<PixelHistory> {
        let mut pair = self.compute_history(rdg, names, bytes)?;
        if pair.current.fresh {
            pair.current.clear(rdg, init[0]);
        }
        if pair.previous.fresh {
            pair.previous.clear(rdg, init[1]);
            // The initialized empty previous frame must be declared as an
            // input so the graph retains its clear and transfer barrier.
            pair.previous.fresh = false;
        }
        Ok(pair)
    }

    /// Lazily allocated for this render extent. Use only in compute passes
    /// submitted on Graphics. All modules sharing a name share the same buffer.
    pub fn compute_buffer(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.compute_allocation(rdg, name, bytes, false)
    }

    /// GPU-written dispatch arguments may share storage with their work queue.
    pub fn compute_queue(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        self.compute_allocation(rdg, name, bytes, true)
    }

    fn compute_allocation(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
        indirect: bool,
    ) -> Result<ComputeBuffer> {
        use std::collections::hash_map::Entry;
        let mut usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST;
        if indirect {
            usage |= vk::BufferUsageFlags::INDIRECT_BUFFER;
        }
        let mut pool = self.gpu_scene.targets.compute_buffers.lock().unwrap();
        let (buf, fresh) = match pool.entry(name) {
            Entry::Occupied(e) => (e.into_mut(), false),
            Entry::Vacant(e) => (
                e.insert(engine_rhi_vulkan::GpuBuffer::new(
                    self.gpu_scene.device.clone(),
                    engine_rhi_vulkan::MemoryClass::Compute,
                    name,
                    bytes,
                    usage,
                    engine_rhi_vulkan::MemoryLocation::GpuOnly,
                )?),
                true,
            ),
        };
        anyhow::ensure!(
            buf.size == bytes && buf.usage.contains(usage),
            "inconsistent compute allocation for {name}"
        );
        let id = if fresh {
            rdg.track_buffer(buf.handle)
        } else {
            rdg.import_graphics_compute(
                buf.handle,
                buf.usage.contains(vk::BufferUsageFlags::INDIRECT_BUFFER),
            )
        };
        Ok(ComputeBuffer {
            id,
            address: buf.device_address,
            fresh,
        })
    }

    pub fn begin_secondary(
        &self,
        worker: usize,
        depth_format: vk::Format,
        extent: vk::Extent2D,
    ) -> Result<SecondaryRecorder<'_>> {
        let cmd = self.cmd_pools.acquire_secondary(worker, self.frame_slot)?;
        SecondaryRecorder::begin_dynamic_rendering(
            &self.gpu_scene.device.device,
            &self.gpu_scene.bindless,
            cmd,
            &[],
            depth_format,
            extent,
        )
    }

    /// Preserve draw order across workers. A failed chunk invalidates the entire pass.
    pub fn record_depth_batches(
        &self,
        batches: &[DrawBatch],
        format: vk::Format,
        extent: vk::Extent2D,
        pipeline: vk::Pipeline,
        draw: impl Fn(&SecondaryRecorder<'_>, &DrawBatch) + Sync,
    ) -> Result<Vec<vk::CommandBuffer>> {
        self.workers.try_map_chunks(batches, |chunk, ctx| {
            let rec = self.begin_secondary(ctx.worker_index, format, extent)?;
            rec.bind_graphics_pipeline(pipeline);
            for batch in chunk {
                draw(&rec, batch);
            }
            rec.finish()
        })
    }
}

/// One replaceable render feature. A feature may produce multiple dispatches,
/// each with its own resource dependencies and queue preference.
pub trait RenderSystem: Send + Sync + 'static {
    fn is_enabled(&self, _env: &RenderContext) -> bool {
        true
    }
    fn uses_local_visibility(&self) -> bool {
        false
    }
    fn uses_surface_queries(&self, _options: &RenderOptions, _scene: &GpuSceneCache) -> bool {
        false
    }
    fn uses_ray_scene(&self) -> bool {
        false
    }
    fn record(
        &self,
        env: &RenderContext,
        graph: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampled_direct_history_follows_shadow_and_denoiser_ownership() {
        let mut config = RenderConfig::default();
        config.options.direct = DirectMode::Clustered;
        config.options.local_shadows = LocalShadows::Off;
        assert!(!config.filter_direct_samples());
        config.options.local_shadows = LocalShadows::Contact;
        assert!(config.filter_direct_samples());
        config.enable_shadows = false;
        assert!(!config.filter_direct_samples());
        config.options.direct = DirectMode::Mega;
        assert!(config.filter_direct_samples());
        config.options.denoise = DenoiseMode::Off;
        assert!(!config.filter_direct_samples());
        config.options.denoise = DenoiseMode::RelaxAtrous;
        config.options.reconstruction.mode =
            crate::reconstruction::ReconstructionMode::RayReconstruction;
        assert!(!config.filter_direct_samples());
        assert!(config.integrate_probes());
    }

    #[test]
    fn light_and_surface_queries_route_independently() -> Result<()> {
        let mut c = RenderConfig::default();
        let all = RayDemand {
            primary: true,
            local: true,
            surface: true,
        };
        c.options.shadow = ShadowMode::Vsm;
        assert_eq!(
            c.ray_demand(true, all)?,
            RayDemand {
                primary: false,
                local: false,
                surface: true
            }
        );
        c.options.local_shadows = LocalShadows::Mega;
        assert_eq!(
            c.ray_demand(true, all)?,
            RayDemand {
                primary: false,
                local: true,
                surface: true
            }
        );
        assert!(c.ray_demand(false, all).is_err());
        c.enable_shadows = false;
        assert!(c.ray_demand(true, all)?.surface);
        c.options.rays = SecondaryRays::Screen;
        assert!(!c.ray_demand(true, all)?.any());
        c.options.rays = SecondaryRays::Mega;
        assert!(!c.ray_demand(false, RayDemand::default())?.any());
        Ok(())
    }
    #[test]
    fn ray_scene_requires_a_consumer_and_handles_missing_features() -> Result<()> {
        let mut config = RenderConfig::default();
        assert!(config.use_ray_scene(true, true)?);
        assert!(!config.use_ray_scene(false, true)?);
        assert!(!config.use_ray_scene(true, false)?);
        config.page_budgets.shadow_job_limit = 8;
        assert!(!config.use_ray_scene(true, true)?);
        config.options.shadow = ShadowMode::Mega;
        assert!(config.use_ray_scene(false, true).is_err());
        config.enable_shadows = false;
        assert!(!config.use_ray_scene(true, true)?);
        Ok(())
    }
}
