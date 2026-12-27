//! Point producers and consumers communicate through a typed blackboard slot.
//! A different producer can provide authored or procedurally generated points.
use super::*;
use engine_render_core::{ComputeBuffer, ParticleMode, PcgMode};

/// World-space float3 position and a u32 seed per point (16 bytes).
#[derive(Clone, Copy)]
pub(crate) struct PcgPoints {
    pub(crate) buffer: ComputeBuffer,
    pub(crate) count: u32,
}

pub(crate) struct WorldScatter;
/// Packed energy accumulation, one u32 per render pixel.
#[derive(Clone, Copy)]
pub(crate) struct ParticleEnergy(pub(crate) ComputeBuffer);
pub(crate) enum ParticleStage {
    Clear,
    Splat,
    Composite,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct Push {
    camera: u64,
    vis: u64,
    points: u64,
    energy: u64,
    point_count: u32,
    grid_side: u32,
    mode: u32,
    hdr: u32,
}
engine_render_core::assert_push_abi!(Push =>
    crate::pipelines::shaders::PCG_POINTS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::PARTICLE_SPLAT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::PARTICLE_RESOLVE_COMP_PUSH_BYTES,
);
impl RenderSystem for WorldScatter {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.pcg != PcgMode::Off
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        const SIDE: u32 = 13;
        let count = SIDE * SIDE * SIDE;
        let buffer = env.transient_buffer_typed(
            rdg,
            engine_render_core::buf::WORLD_POINTS,
            u64::from(count),
        )?;
        let pc = Push {
            camera: env.frame_buffers().camera_buf.device_address,
            points: buffer.address,
            point_count: count,
            grid_side: SIDE,
            ..Default::default()
        };
        let pipes = crate::pipelines::ParticlesPipelines::get(env)?;
        let grid = env.config.options.pcg == PcgMode::Grid;
        rdg.add_system(
            if grid { "PcgGrid" } else { "PcgScatter" },
            RdgQueue::AsyncCompute,
            vec![],
            vec![(buffer.id, RdgBufferUsage::ComputeStorageWrite)],
            GpuCommand::compute(
                pipes.pcg_points,
                &Push {
                    mode: u32::from(grid),
                    ..pc
                },
                [count.div_ceil(64), 1, 1],
            ),
            false,
        );
        bb.insert_custom(PcgPoints { buffer, count });
        Ok(())
    }
}

impl RenderSystem for ParticleStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.particles != ParticleMode::Off
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let t = &env.gpu_scene.viewport.targets;
        let points = bb.get_custom::<PcgPoints>().copied();
        if points.is_some_and(|p| p.count == 0) {
            return Ok(());
        }
        if matches!(self, Self::Clear) {
            let energy = env.transient_buffer_typed(
                rdg,
                engine_render_core::buf::PARTICLE_ENERGY,
                u64::from(t.width) * u64::from(t.height),
            )?;
            rdg.fill_buffer_on_queue("ParticleClear", RdgQueue::AsyncCompute, energy.id, 0);
            bb.insert_custom(ParticleEnergy(energy));
            return Ok(());
        }
        let energy = bb
            .get_custom::<ParticleEnergy>()
            .ok_or_else(|| anyhow::anyhow!("particle systems require ParticleEnergy"))?
            .0;
        let hdr = bb.hdr_color;
        let pc = Push {
            camera: env.frame_buffers().camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            points: points.map_or(0, |p| p.buffer.address),
            energy: energy.address,
            point_count: points.map_or(1, |p| p.count),
            grid_side: 0,
            mode: u32::from(env.config.options.particles == ParticleMode::Snow),
            hdr: rdg.image_info(hdr).storage_slot,
        };
        let pipes = crate::pipelines::ParticlesPipelines::get(env)?;
        if matches!(self, Self::Splat) {
            let mut buffers = vec![
                (
                    rdg.track_buffer(t.vis64_buf.handle),
                    RdgBufferUsage::ComputeStorageRead,
                ),
                (energy.id, RdgBufferUsage::ComputeStorageReadWrite),
            ];
            if let Some(points) = points {
                buffers.push((points.buffer.id, RdgBufferUsage::ComputeStorageRead));
            }
            rdg.add_system(
                "ParticleSimulateAndSplat",
                RdgQueue::AsyncCompute,
                vec![],
                buffers,
                GpuCommand::compute(pipes.particle_splat, &pc, [pc.point_count, 1, 1]),
                false,
            );
        } else {
            rdg.add_system(
                "ParticleComposite",
                RdgQueue::Graphics,
                vec![RdgImageAccess::all(hdr, RdgUsage::ComputeStorageReadWrite)],
                vec![(energy.id, RdgBufferUsage::ComputeStorageRead)],
                GpuCommand::compute(
                    pipes.particle_resolve,
                    &pc,
                    [t.width.div_ceil(8), t.height.div_ceil(8), 1],
                ),
                false,
            );
        }
        Ok(())
    }
}
