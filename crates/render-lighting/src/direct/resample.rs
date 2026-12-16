//! Reuse only the stochastic tail, before any current-frame shadow query.
use super::{LightProposals, slots};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuSystemGraph, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage, RenderBlackboard,
    RenderContext, RenderSystem,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightResamplePush {
    camera: u64,
    packets: u64,
    queue: u64,
    previous: u64,
    current: u64,
    guide: u64,
    support: u64,
    gbuf: u32,
    ltc: u32,
    motion: u32,
    stride: u32,
    noise: u32,
    _pad: u32,
}
const _: () = assert!(std::mem::size_of::<LightResamplePush>() == 80);

pub struct ResampleLocalLights;
impl RenderSystem for ResampleLocalLights {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let opts = env.config.options;
        opts.direct.sampled() && opts.restir.direct
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use RdgBufferUsage::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let cells = bb
            .get_custom::<LightProposals>()
            .context("missing MegaLights proposals")?;
        let scene = &env.gpu_scene;
        let fb = &scene.frame_bufs[env.frame_slot];
        let t = &scene.targets;
        let pixels = u64::from(t.width) * u64::from(t.height);
        // One stamped DiHistory per possible owner. Sparse writes never
        // require clearing old frames, only initializing the allocation.
        let history = env.sparse_history(
            rdg,
            ["DiReservoirA", "DiReservoirB"],
            pixels * 32,
            ["ResetDiReservoir", "ResetPreviousDiReservoir"],
        )?;
        let support = cells.support.context("missing proposal support")?;
        let mut buffers = vec![
            (cells.packets.id, Both),
            (support.id, Read),
            (cells.queue.id, Read),
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(t.surface_buf.handle), Read),
            (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
            (rdg.track_buffer(scene.material_table_buf.handle), Read),
            (rdg.track_buffer(fb.lights_buf.handle), Read),
            (rdg.track_buffer(fb.feedback_buf.handle), Both),
        ];
        history.declare(rdg, &mut buffers);
        let images = [bb.gbuf_albedo, bb.gbuf_normal, bb.motion_vectors]
            .map(|id| RdgImageAccess::all(id, RdgUsage::ShaderSampledRead));
        let guide = if let Some(previous) = cells.previous_visibility(env) {
            buffers.push((previous.id, Read));
            previous.address
        } else {
            0
        };
        let pc = LightResamplePush {
            guide,
            support: support.address,
            camera: fb.camera_buf.device_address,
            packets: cells.packets.address,
            queue: cells.queue.address,
            previous: history.previous_address(),
            current: history.current.address,
            gbuf: slots(
                rdg.image_info(bb.gbuf_albedo).sampled_slot,
                rdg.image_info(bb.gbuf_normal).sampled_slot,
            ),
            ltc: slots(
                scene.lighting_luts.ltc_matrix,
                scene.lighting_luts.ltc_amplitude,
            ),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            stride: env.config.options.direct.sample_stride(),
            noise: scene.lighting_luts.blue_noise,
            _pad: 0,
        };
        rdg.add_system(
            "ResampleLocalLights",
            RdgQueue::Graphics,
            images.into(),
            buffers,
            crate::dispatch::indirect(
                cells.queue,
                scene.pipelines.resample_direct,
                bytemuck::bytes_of(&pc).to_vec(),
                false,
            ),
            false,
        );
        Ok(())
    }
}
