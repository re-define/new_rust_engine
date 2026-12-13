//! Pluggable Modular Rendering Framework traits.
//! Geometry, Materials, Shadows, Lighting, Denoising, Effects, and Post-Processing
//! live in completely separate crates and collaborate ONLY through `RenderBlackboard` + `GpuSystemGraph`.

use crate::blackboard::RenderBlackboard;
use crate::gpu_scene::{DrawBatch, GpuSceneCache};
use crate::rdg::GpuSystemGraph;
use crate::snapshot::{GpuAtmosphereParams, RenderSnapshot};
use anyhow::Result;
use engine_assets::GpuWorldSurfaceParams;
use engine_jobs::WorkerPool;
use engine_rhi_vulkan::{SecondaryRecorder, WorkerCommandPools, vk};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RenderStage {
    VisibilityGeometry,
    Shadow,
    MaterialShading,
    Lighting,
    Denoise,
    EffectsAndSky,
    PostProcess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenoiseMode {
    Off = 0,
    RelaxAtrous = 1,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ShadowMode {
    #[default]
    Auto,
    Mega,
    Vsm,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DirectMode {
    #[default]
    Mega,
    Clustered,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IndirectMode {
    #[default]
    Gi12,
    Ibl,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ParticleMode {
    #[default]
    Fireflies,
    Snow,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PcgMode {
    #[default]
    Scatter,
    Grid,
    Off,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RenderOptions {
    pub shadow: ShadowMode,
    pub direct: DirectMode,
    pub indirect: IndirectMode,
    pub particles: ParticleMode,
    pub pcg: PcgMode,
}
#[derive(Clone, Copy, Debug)]
pub struct RenderConfig {
    pub options: RenderOptions,
    pub enable_shadows: bool,
    pub page_budgets: crate::PageBudgets,
    pub denoise_mode: DenoiseMode,
    pub enable_taa: bool,
    pub taa_blend: f32,
    /// Scene-authored generic Atmosphere & Volumetric Fog parameter collection.
    pub atmosphere: GpuAtmosphereParams,
    /// Scene-authored generic World Surface Parameter Collection (triplanar terrain layers,
    /// top-coat deposition, and global wetness).
    pub world_surface: GpuWorldSurfaceParams,
}

impl RenderConfig {
    pub fn use_ray_scene(&self, supported: bool, requested: bool) -> Result<bool> {
        if !self.enable_shadows || !requested {
            return Ok(false);
        }
        match self.options.shadow {
            ShadowMode::Auto => Ok(supported && self.page_budgets.shadow_job_limit == u32::MAX),
            ShadowMode::Vsm => Ok(false),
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
            options: Default::default(),
            page_budgets: crate::PageBudgets::default(),
            denoise_mode: DenoiseMode::RelaxAtrous,
            enable_taa: true,
            taa_blend: 0.16,
            atmosphere: GpuAtmosphereParams::default(),
            world_surface: GpuWorldSurfaceParams::default(),
        }
    }
}

/// Shared execution environment passed into every modular render plugin during Render Thread build.
pub struct ModuleBuildEnv<'a> {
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
    pub handle: vk::Buffer,
    pub fresh: bool,
}
impl ComputeBuffer {
    pub fn clear(&self, rdg: &mut GpuSystemGraph, pass: &'static str) {
        rdg.add_system(
            pass,
            crate::RdgQueue::Graphics,
            vec![],
            vec![(self.id, crate::RdgBufferUsage::TransferDst)],
            crate::GpuCommand::FillBuffer {
                buffer: self.handle,
                value: 0,
            },
            false,
        );
    }
}
impl ModuleBuildEnv<'_> {
    /// Lazily allocated for this render extent. Use only in compute passes
    /// submitted on Graphics. All modules sharing a name share the same buffer.
    pub fn compute_buffer(
        &self,
        rdg: &mut GpuSystemGraph,
        name: &'static str,
        bytes: u64,
    ) -> Result<ComputeBuffer> {
        use std::collections::hash_map::Entry;
        let mut pool = self.gpu_scene.targets.compute_buffers.lock().unwrap();
        let (buf, fresh) = match pool.entry(name) {
            Entry::Occupied(e) => (e.into_mut(), false),
            Entry::Vacant(e) => (
                e.insert(engine_rhi_vulkan::GpuBuffer::new(
                    self.gpu_scene.device.clone(),
                    name,
                    bytes,
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                    gpu_allocator::MemoryLocation::GpuOnly,
                )?),
                true,
            ),
        };
        anyhow::ensure!(buf.size == bytes, "inconsistent buffer size for {name}");
        let id = if fresh {
            rdg.track_buffer(buf.handle)
        } else {
            rdg.import_graphics_compute(buf.handle)
        };
        Ok(ComputeBuffer {
            id,
            address: buf.device_address,
            handle: buf.handle,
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

/// Generic pluggable render module (Geometry / Material / Effects).
pub trait RenderModule: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn stage(&self) -> RenderStage;
    fn is_enabled(&self, env: &ModuleBuildEnv) -> bool {
        let _ = env;
        true
    }
    fn build_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Dedicated pluggable Shadow Algorithm (Directional VSM / Skinned VSM / CSM).
pub trait ShadowAlgorithm: Send + Sync + 'static {
    /// Opt into building a ray scene when the device supports it.
    fn uses_ray_scene(&self) -> bool {
        false
    }
    fn name(&self) -> &'static str;
    fn build_shadow_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Dedicated pluggable Lighting Algorithm (Direct Physical Lights / ReSTIR / GI / IBL).
pub trait LightingAlgorithm: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn build_lighting_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Dedicated pluggable Denoiser Backend (NRD ReLAX / À-trous / PassThrough hot-switchable).
pub trait DenoiserBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn build_denoise_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Dedicated pluggable Post-Processing Stage (TAA / Bloom / ACES ToneMapping).
pub trait PostProcessStage: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn order(&self) -> u32;
    fn build_post_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Composable top-level modular pipeline assembling independent feature crates with zero hardwiring.
pub struct ModularRenderPipeline {
    pub geometry_modules: Vec<Box<dyn RenderModule>>,
    pub shadow_algorithms: Vec<Box<dyn ShadowAlgorithm>>,
    pub material_modules: Vec<Box<dyn RenderModule>>,
    pub lighting_algorithms: Vec<Box<dyn LightingAlgorithm>>,
    pub denoiser: Box<dyn DenoiserBackend>,
    pub effect_modules: Vec<Box<dyn RenderModule>>,
    pub post_stages: Vec<Box<dyn PostProcessStage>>,
}

impl ModularRenderPipeline {
    pub fn build_frame_graph(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()> {
        for m in &self.geometry_modules {
            if m.is_enabled(env) {
                m.build_passes(env, rdg, blackboard)?;
            }
        }
        // UE 5.7 Visibility Buffer order: Geometry -> Tile-Classified Deferred Material Resolve -> Shadows -> Lighting!
        for m in &self.material_modules {
            if m.is_enabled(env) {
                m.build_passes(env, rdg, blackboard)?;
            }
        }
        if env.config.enable_shadows {
            for s in &self.shadow_algorithms {
                s.build_shadow_passes(env, rdg, blackboard)?;
            }
        }
        for l in &self.lighting_algorithms {
            l.build_lighting_passes(env, rdg, blackboard)?;
        }
        self.denoiser.build_denoise_passes(env, rdg, blackboard)?;
        for e in &self.effect_modules {
            if e.is_enabled(env) {
                e.build_passes(env, rdg, blackboard)?;
            }
        }
        let mut post_order: Vec<usize> = (0..self.post_stages.len()).collect();
        post_order.sort_by_key(|&i| self.post_stages[i].order());
        for i in post_order {
            self.post_stages[i].build_post_passes(env, rdg, blackboard)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
