//! Feature systems share a read-only frame and emit GPU systems into a single graph.

use crate::blackboard::RenderBlackboard;
use crate::gpu_scene::{DrawBatch, GpuSceneCache};
use crate::rdg::GpuSystemGraph;
use crate::snapshot::{GpuAtmosphereParams, RenderSnapshot};
use anyhow::Result;
use engine_assets::GpuWorldSurfaceParams;
use engine_jobs::WorkerPool;
use engine_rhi_vulkan::{SecondaryRecorder, WorkerCommandPools, vk};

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
    /// Build diagnostic nodes, edges and queue assignments only for selected frames.
    pub capture_graph: bool,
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
            capture_graph: false,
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

/// Immutable render ECS access. Writes are declared on GPU systems.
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

/// One replaceable render feature. A feature may produce multiple dispatches,
/// each with its own resource dependencies and queue preference.
pub trait RenderSystem: Send + Sync + 'static {
    fn is_enabled(&self, _env: &ModuleBuildEnv) -> bool {
        true
    }
    fn uses_ray_scene(&self) -> bool {
        false
    }
    fn record(
        &self,
        env: &ModuleBuildEnv,
        graph: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> Result<()>;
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
