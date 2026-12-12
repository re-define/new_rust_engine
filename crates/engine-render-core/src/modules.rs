//! Pluggable Modular Rendering Framework traits.
//! Geometry, Materials, Shadows, Lighting, Denoising, Effects, and Post-Processing
//! live in completely separate crates and collaborate ONLY through `RenderBlackboard` + `RdgBuilder`.

use crate::blackboard::RenderBlackboard;
use crate::gpu_scene::{DrawBatch, GpuSceneCache};
use crate::rdg::RdgBuilder;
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

#[derive(Clone, Copy, Debug)]
pub struct RenderConfig {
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

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            enable_shadows: true,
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

impl ModuleBuildEnv<'_> {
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
        rdg: &mut RdgBuilder,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Dedicated pluggable Shadow Algorithm (Directional VSM / Skinned VSM / CSM).
pub trait ShadowAlgorithm: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn build_shadow_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Dedicated pluggable Lighting Algorithm (Direct Physical Lights / ReSTIR / GI / IBL).
pub trait LightingAlgorithm: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn build_lighting_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
}

/// Dedicated pluggable Denoiser Backend (NRD ReLAX / À-trous / PassThrough hot-switchable).
pub trait DenoiserBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn build_denoise_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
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
        rdg: &mut RdgBuilder,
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
        rdg: &mut RdgBuilder,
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
