//! Resample a direction inside each eligible stratum. The compact queue
//! and its budget are immutable. Tracing replaces each phase with a hit.
use super::{RAYS, ScreenProbeSeeds};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::ComputeBuffer;
use engine_render_core::{
    GpuSystemGraph, IndirectMode, RdgBufferUsage, RdgQueue, RenderBlackboard, RenderContext,
    RenderSystem,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct ProbeResamplePush {
    camera: u64,
    seeds: u64,
    work: u64,
    reprojection: u64,
    atlas: u64,
    previous: u64,
    current: u64,
    phases: u64,
    noise: u32,
    _pad: u32,
}
const _: () = assert!(size_of::<ProbeResamplePush>() == 72);

/// Compact work and matched surfaces produced by GiScheduleRays. An
/// optional provider may write one uint2 to output per dispatched job.
/// The trace consumes it in place before writing the measured light.
#[derive(Clone, Copy)]
pub struct ProbeRayQueue {
    pub seeds: ScreenProbeSeeds,
    pub work: ComputeBuffer,
    pub reprojection: ComputeBuffer,
    pub previous: Option<ComputeBuffer>,
    pub output: ComputeBuffer,
}

/// Published only after the producer has been recorded. Each element is
/// a packed unit-square phase and an f32 normalization. Zero selects the
/// scheduled blue-noise phase. See sampling/storage.slang.
#[derive(Clone, Copy)]
pub struct ProbeRayPhases(pub ComputeBuffer);

pub struct ResampleProbeRays;
impl RenderSystem for ResampleProbeRays {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let opts = env.config.options;
        opts.indirect == IndirectMode::Gi12 && opts.restir.indirect
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use RdgBufferUsage::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        let gi = *bb
            .get_custom::<ProbeRayQueue>()
            .context("missing GI proposals")?;
        let scene = &env.gpu_scene;
        let fb = &scene.frame_bufs[env.frame_slot];
        // One 16-byte PhaseHistory per stable probe and unsplit direction.
        let bytes = u64::from(gi.seeds.count) * u64::from(RAYS) * 16;
        let history = env.sparse_history(
            rdg,
            ["GiReservoirA", "GiReservoirB"],
            bytes,
            ["ResetGiReservoir", "ResetPreviousGiReservoir"],
        )?;
        let mut buffers = vec![
            (gi.work.id, Read),
            (gi.seeds.samples.id, Read),
            (gi.reprojection.id, Read),
            (gi.output.id, Write),
            (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
            (rdg.track_buffer(fb.feedback_buf.handle), Both),
        ];
        let atlas = if let Some(atlas) = gi.previous
            && !atlas.fresh
        {
            buffers.push((atlas.id, Read));
            atlas.address
        } else {
            0
        };
        history.declare(rdg, &mut buffers);
        let pc = ProbeResamplePush {
            camera: fb.camera_buf.device_address,
            seeds: gi.seeds.samples.address,
            work: gi.work.address,
            reprojection: gi.reprojection.address,
            atlas,
            previous: history.previous_address(),
            current: history.current.address,
            phases: gi.output.address,
            noise: scene.lighting_luts.blue_noise,
            _pad: 0,
        };
        rdg.add_system(
            "GiResample",
            RdgQueue::Graphics,
            vec![],
            buffers,
            crate::dispatch::indirect(
                gi.work,
                scene.pipelines.gi_resample,
                bytemuck::bytes_of(&pc).to_vec(),
                false,
            ),
            false,
        );
        bb.insert_custom(ProbeRayPhases(gi.output));
        Ok(())
    }
}
