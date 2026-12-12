//! Point producers and consumers communicate through a typed blackboard slot.
//! A different producer can provide authored or procedurally generated points.
use super::*;
use engine_render_core::modules::{ComputeBuffer, ParticleMode, PcgMode};

/// World-space float3 position and a u32 seed per point (16 bytes).
#[derive(Clone, Copy)]
pub struct PcgPoints {
    pub buffer: ComputeBuffer,
    pub count: u32,
}

pub struct WorldScatter;
pub struct ParticleSystem;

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
impl RenderModule for WorldScatter {
    fn name(&self) -> &'static str {
        "WorldScatter"
    }
    fn stage(&self) -> RenderStage {
        RenderStage::EffectsAndSky
    }
    fn is_enabled(&self, env: &ModuleBuildEnv) -> bool {
        env.config.options.pcg != PcgMode::Off
    }
    fn build_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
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
        rdg.add_pass_full(
            if grid { "PcgGrid" } else { "PcgScatter" },
            RdgQueue::Graphics,
            vec![],
            vec![(buffer.id, RdgBufferUsage::ComputeStorageWrite)],
            RdgPassKind::Compute {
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

impl RenderModule for ParticleSystem {
    fn name(&self) -> &'static str {
        "ParticleSystem"
    }
    fn stage(&self) -> RenderStage {
        RenderStage::EffectsAndSky
    }
    fn is_enabled(&self, env: &ModuleBuildEnv) -> bool {
        env.config.options.particles != ParticleMode::Off
    }
    fn build_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let t = &env.gpu_scene.targets;
        let energy = env.compute_buffer(
            rdg,
            "ParticleEnergy",
            u64::from(t.width) * u64::from(t.height) * 4,
        )?;
        let hdr = bb.hdr_color.unwrap();
        let vis = rdg.track_buffer(t.vis64_buf.handle);
        let mut buffers = vec![
            (vis, RdgBufferUsage::ComputeStorageRead),
            (energy.id, RdgBufferUsage::ComputeStorageReadWrite),
        ];
        let mut pc = Push {
            camera: env.gpu_scene.frame_bufs[env.frame_slot]
                .camera_buf
                .device_address,
            vis: t.vis64_buf.device_address,
            points: 0,
            energy: energy.address,
            point_count: 1,
            grid_side: 0,
            mode: u32::from(env.config.options.particles == ParticleMode::Snow),
            hdr: rdg.image_info(hdr).storage_slot,
        };
        if let Some(points) = bb.get_custom::<PcgPoints>() {
            if points.count == 0 {
                return Ok(());
            }
            buffers.push((points.buffer.id, RdgBufferUsage::ComputeStorageRead));
            pc.points = points.buffer.address;
            pc.point_count = points.count;
        }
        energy.clear(rdg, "ParticleClear");
        rdg.add_pass_full(
            "ParticleSimulateAndSplat",
            RdgQueue::Graphics,
            vec![],
            buffers,
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.particle_splat,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [pc.point_count, 1, 1],
            },
            false,
        );
        rdg.add_pass_full(
            "ParticleComposite",
            RdgQueue::Graphics,
            vec![RdgImageAccess::all(hdr, RdgUsage::ComputeStorageReadWrite)],
            vec![(energy.id, RdgBufferUsage::ComputeStorageRead)],
            RdgPassKind::Compute {
                pipeline: env.gpu_scene.pipelines.particle_resolve,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [t.width.div_ceil(8), t.height.div_ceil(8), 1],
            },
            false,
        );
        Ok(())
    }
}
