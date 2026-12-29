//! Point producers and consumers communicate through a typed blackboard slot.
//! With PCG disabled, the splat shader emits from a single camera-local point.
use crate::pipelines::ParticlesPipelines;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BlackboardSlot, ComputeBuffer, GpuCommand, GpuSystemGraph, ParticleMode, PcgMode,
    RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage, RenderBlackboard, RenderContext,
    RenderSystem, prod,
};

/// World-space float3 position and a u32 seed per point (16 bytes).
#[derive(Clone, Copy)]
struct PcgPoints {
    buffer: ComputeBuffer,
    count: u32,
}

impl BlackboardSlot for PcgPoints {
    type Product = prod::PcgPoints;
    type Value = Self;
}

pub(crate) struct WorldScatter;
/// Packed energy accumulation, one u32 per render pixel.
struct ParticleEnergy;

impl BlackboardSlot for ParticleEnergy {
    type Product = prod::ParticleEnergy;
    type Value = ComputeBuffer;
}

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
        let camera = &env.frame_buffers().camera_buf;
        let grid = env.config.options.pcg == PcgMode::Grid;
        let pc = Push {
            camera: camera.device_address,
            points: buffer.address,
            point_count: count,
            grid_side: SIDE,
            mode: u32::from(grid),
            ..Default::default()
        };
        let pipes = ParticlesPipelines::get(env)?;
        let buffers = vec![
            (
                rdg.track_buffer(camera.handle),
                RdgBufferUsage::ComputeStorageRead,
            ),
            (buffer.id, RdgBufferUsage::ComputeStorageWrite),
        ];
        rdg.add_system(
            if grid { "PcgGrid" } else { "PcgScatter" },
            RdgQueue::AsyncCompute,
            vec![],
            buffers,
            GpuCommand::compute(pipes.pcg_points, &pc, [count.div_ceil(64), 1, 1]),
            false,
        );
        bb.insert_slot::<PcgPoints>(PcgPoints { buffer, count });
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
        match self {
            Self::Clear => clear_energy(env, rdg, bb),
            Self::Splat => splat_particles(env, rdg, bb),
            Self::Composite => composite_particles(env, rdg, bb),
        }
    }
}

fn clear_energy(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
) -> Result<()> {
    let t = &env.gpu_scene.viewport.targets;
    let energy = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::PARTICLE_ENERGY,
        u64::from(t.width) * u64::from(t.height),
    )?;
    rdg.fill_buffer_on_queue("ParticleClear", RdgQueue::AsyncCompute, energy.id, 0);
    bb.insert_slot::<ParticleEnergy>(energy);
    Ok(())
}

fn splat_particles(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &RenderBlackboard,
) -> Result<()> {
    let t = &env.gpu_scene.viewport.targets;
    let energy = bb.require_slot::<ParticleEnergy>()?;
    let camera = &env.frame_buffers().camera_buf;
    let pipes = ParticlesPipelines::get(env)?;
    let mut buffers = Vec::with_capacity(4);
    buffers.extend([
        (
            rdg.track_buffer(camera.handle),
            RdgBufferUsage::ComputeStorageRead,
        ),
        (
            rdg.track_buffer(t.vis64_buf.handle),
            RdgBufferUsage::ComputeStorageRead,
        ),
        (energy.id, RdgBufferUsage::ComputeStorageReadWrite),
    ]);
    let mut pc = Push {
        camera: camera.device_address,
        vis: t.vis64_buf.device_address,
        energy: energy.address,
        point_count: 1, // With PCG disabled the shader uses one camera-local emitter.
        mode: u32::from(env.config.options.particles == ParticleMode::Snow),
        ..Default::default()
    };
    if let Some(points) = bb.slot::<PcgPoints>() {
        pc.points = points.buffer.address;
        pc.point_count = points.count;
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
    Ok(())
}

fn composite_particles(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &RenderBlackboard,
) -> Result<()> {
    let t = &env.gpu_scene.viewport.targets;
    let energy = bb.require_slot::<ParticleEnergy>()?;
    let hdr = bb.hdr_color;
    let camera = &env.frame_buffers().camera_buf;
    let pipes = ParticlesPipelines::get(env)?;
    let pc = Push {
        camera: camera.device_address,
        energy: energy.address,
        mode: u32::from(env.config.options.particles == ParticleMode::Snow),
        hdr: rdg.image_info(hdr).storage_slot,
        ..Default::default()
    };
    let buffers = vec![
        (
            rdg.track_buffer(camera.handle),
            RdgBufferUsage::ComputeStorageRead,
        ),
        (energy.id, RdgBufferUsage::ComputeStorageRead),
    ];
    rdg.add_system(
        "ParticleComposite",
        RdgQueue::Graphics,
        vec![RdgImageAccess::all(hdr, RdgUsage::ComputeStorageReadWrite)],
        buffers,
        GpuCommand::compute(
            pipes.particle_resolve,
            &pc,
            [t.width.div_ceil(8), t.height.div_ceil(8), 1],
        ),
        false,
    );
    Ok(())
}
