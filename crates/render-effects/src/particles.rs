//! Point producers and consumers communicate through a typed blackboard slot.
//! A different producer can provide authored or procedurally generated points.
use super::*;
use engine_render_core::{ComputeBuffer, ParticleMode, PcgMode};

/// World-space float3 position and a u32 seed per point (16 bytes).
#[derive(Clone, Copy)]
pub struct PcgPoints {
    pub buffer: ComputeBuffer,
    pub count: u32,
}

pub struct WorldScatter;
/// Packed energy accumulation, one u32 per render pixel.
#[derive(Clone, Copy)]
pub struct ParticleEnergy(pub ComputeBuffer);
pub enum ParticleStage {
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
        let buffer = env.compute_buffer(rdg, "WorldPoints", u64::from(count) * 16)?;
        let pc = Push {
            camera: env.gpu_scene.frame_bufs[env.frame_slot]
                .camera_buf
                .device_address,
            points: buffer.address,
            point_count: count,
            grid_side: SIDE,
            ..Default::default()
        };
        let grid = env.config.options.pcg == PcgMode::Grid;
        rdg.add_system(
            if grid { "PcgGrid" } else { "PcgScatter" },
            RdgQueue::Graphics,
            vec![],
            vec![(buffer.id, RdgBufferUsage::ComputeStorageWrite)],
            GpuCommand::Compute {
                pipeline: env.gpu_scene.pipelines.pcg_points,
                push_constants: bytemuck::bytes_of(&Push {
                    mode: u32::from(grid),
                    ..pc
                })
                .to_vec(),
                groups: [count.div_ceil(64), 1, 1],
            },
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
        let t = &env.gpu_scene.targets;
        let points = bb.get_custom::<PcgPoints>().copied();
        if points.is_some_and(|p| p.count == 0) {
            return Ok(());
        }
        if matches!(self, Self::Clear) {
            let energy = env.compute_buffer(
                rdg,
                "ParticleEnergy",
                u64::from(t.width) * u64::from(t.height) * 4,
            )?;
            energy.clear(rdg, "ParticleClear");
            bb.insert_custom(ParticleEnergy(energy));
            return Ok(());
        }
        let energy = bb
            .get_custom::<ParticleEnergy>()
            .ok_or_else(|| anyhow::anyhow!("particle systems require ParticleEnergy"))?
            .0;
        let hdr = bb.hdr_color;
        let pc = Push {
            camera: env.gpu_scene.frame_bufs[env.frame_slot]
                .camera_buf
                .device_address,
            vis: t.vis64_buf.device_address,
            points: points.map_or(0, |p| p.buffer.address),
            energy: energy.address,
            point_count: points.map_or(1, |p| p.count),
            grid_side: 0,
            mode: u32::from(env.config.options.particles == ParticleMode::Snow),
            hdr: rdg.image_info(hdr).storage_slot,
        };
        let push_constants = bytemuck::bytes_of(&pc).to_vec();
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
                RdgQueue::Graphics,
                vec![],
                buffers,
                GpuCommand::Compute {
                    pipeline: env.gpu_scene.pipelines.particle_splat,
                    push_constants,
                    groups: [pc.point_count, 1, 1],
                },
                false,
            );
        } else {
            rdg.add_system(
                "ParticleComposite",
                RdgQueue::Graphics,
                vec![RdgImageAccess::all(hdr, RdgUsage::ComputeStorageReadWrite)],
                vec![(energy.id, RdgBufferUsage::ComputeStorageRead)],
                GpuCommand::Compute {
                    pipeline: env.gpu_scene.pipelines.particle_resolve,
                    push_constants,
                    groups: [t.width.div_ceil(8), t.height.div_ceil(8), 1],
                },
                false,
            );
        }
        Ok(())
    }
}
