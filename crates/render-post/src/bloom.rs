//! 6-mip exposure-adaptive Karis prefilter and Dual-Kawase bloom pyramid.

use crate::{camera_read, pipelines};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BloomSlot, BloomTargets, GpuCommand, GpuSystemGraph, GraphProduct, MAX_BLOOM_MIPS,
    RdgImageAccess, RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem,
    RenderSystemGraph, SystemSpec as S, TaaHistorySlot, prod,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct BloomPush {
    camera_bda: u64,
    exposure_bda: u64,
    src_slot: u32,
    dst_slot: u32,
    dst_w: u32,
    dst_h: u32,
    threshold: f32,
    knee: f32,
    blend_weight: f32,
    firefly_cap: f32,
}
engine_render_core::assert_push_abi!(BloomPush =>
    pipelines::shaders::BLOOM_PREFILTER_COMP_PUSH_BYTES,
    pipelines::shaders::BLOOM_DOWN_COMP_PUSH_BYTES,
    pipelines::shaders::BLOOM_UP_COMP_PUSH_BYTES,
);

const DOWN_NAMES: [&str; MAX_BLOOM_MIPS] = [
    "BloomPrefilterDownMip0",
    "BloomDownMip1",
    "BloomDownMip2",
    "BloomDownMip3",
    "BloomDownMip4",
    "BloomDownMip5",
];
const UP_NAMES: [&str; MAX_BLOOM_MIPS - 1] = [
    "BloomUpMip0",
    "BloomUpMip1",
    "BloomUpMip2",
    "BloomUpMip3",
    "BloomUpMip4",
];
const MIPS: [&[&str]; MAX_BLOOM_MIPS] = [
    &[prod::Bloom0::NAME],
    &[prod::Bloom1::NAME],
    &[prod::Bloom2::NAME],
    &[prod::Bloom3::NAME],
    &[prod::Bloom4::NAME],
    &[prod::Bloom5::NAME],
];

#[derive(Clone, Copy)]
enum BloomStage {
    Down(usize),
    Up(usize),
}

struct BloomPyramid {
    targets: BloomTargets,
    levels: usize,
    m0_w: u32,
    m0_h: u32,
}

impl BloomPyramid {
    #[inline]
    fn mip_extent(&self, lvl: usize) -> (u32, u32) {
        ((self.m0_w >> lvl).max(1), (self.m0_h >> lvl).max(1))
    }

    fn record_down(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        pipes: &pipelines::PostPipelines,
        lvl: usize,
    ) -> Result<()> {
        debug_assert!(lvl < self.levels, "bloom level {lvl} is not allocated");
        let mut buffers = Vec::new();
        let (dst_w, dst_h) = self.mip_extent(lvl);
        let mut pc = BloomPush {
            dst_slot: self.targets.mip_slots_u[lvl],
            dst_w,
            dst_h,
            blend_weight: 1.0,
            firefly_cap: 16.0,
            ..BloomPush::zeroed()
        };
        let (src, pipeline) = if lvl == 0 {
            let taa_next = bb.require_slot::<TaaHistorySlot>()?.next;
            buffers.push(camera_read(env, rdg));
            pc.camera_bda = env.frame_buffers().camera_buf.device_address;
            pc.exposure_bda = env.read_exposure(rdg, &mut buffers)?;
            pc.src_slot = rdg.image_info(taa_next).sampled_slot;
            pc.threshold = 1.15;
            pc.knee = 0.65;
            (
                RdgImageAccess::all(taa_next, RdgUsage::ShaderSampledRead),
                pipes.bloom_prefilter,
            )
        } else {
            let prev = lvl - 1;
            pc.src_slot = self.targets.mip_slots_s[prev];
            (
                RdgImageAccess::mip(
                    self.targets.pyramid,
                    prev as u32,
                    RdgUsage::ShaderSampledRead,
                ),
                pipes.bloom_down,
            )
        };
        rdg.add_system(
            DOWN_NAMES[lvl],
            RdgQueue::Graphics,
            vec![
                src,
                RdgImageAccess::mip(
                    self.targets.pyramid,
                    lvl as u32,
                    RdgUsage::ComputeStorageWrite,
                ),
            ],
            buffers,
            GpuCommand::compute(pipeline, &pc, [dst_w.div_ceil(8), dst_h.div_ceil(8), 1]),
            false,
        );
        Ok(())
    }

    fn record_up(
        &self,
        rdg: &mut GpuSystemGraph,
        pipes: &pipelines::PostPipelines,
        src_lvl: usize,
    ) {
        const WEIGHTS: [f32; MAX_BLOOM_MIPS - 1] = [0.70, 0.75, 0.80, 0.85, 0.85];
        debug_assert!(
            (1..self.levels).contains(&src_lvl),
            "invalid bloom source level {src_lvl}"
        );
        let dst_lvl = src_lvl - 1;
        let (dst_w, dst_h) = self.mip_extent(dst_lvl);
        let up_pc = BloomPush {
            src_slot: self.targets.mip_slots_s[src_lvl],
            dst_slot: self.targets.mip_slots_u[dst_lvl],
            dst_w,
            dst_h,
            blend_weight: WEIGHTS[dst_lvl],
            firefly_cap: 16.0,
            ..BloomPush::zeroed()
        };
        rdg.add_system(
            UP_NAMES[dst_lvl],
            RdgQueue::Graphics,
            vec![
                RdgImageAccess::mip(
                    self.targets.pyramid,
                    src_lvl as u32,
                    RdgUsage::ShaderSampledRead,
                ),
                RdgImageAccess::mip(
                    self.targets.pyramid,
                    dst_lvl as u32,
                    RdgUsage::ComputeStorageReadWrite,
                ),
            ],
            vec![],
            GpuCommand::compute(
                pipes.bloom_up,
                &up_pc,
                [dst_w.div_ceil(8), dst_h.div_ceil(8), 1],
            ),
            false,
        );
    }
}

pub(super) fn add_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new(DOWN_NAMES[0])
            .reads(&[
                prod::View::NAME,
                prod::ResolvedHdr::NAME,
                prod::Exposure::NAME,
            ])
            .writes(MIPS[0]),
        BloomStage::Down(0),
    );
    for lvl in 1..MAX_BLOOM_MIPS {
        g.add(
            S::new(DOWN_NAMES[lvl])
                .reads(MIPS[lvl - 1])
                .writes(MIPS[lvl]),
            BloomStage::Down(lvl),
        );
    }
    for lvl in (1..MAX_BLOOM_MIPS).rev() {
        g.add(
            S::new(UP_NAMES[lvl - 1])
                .reads(MIPS[lvl])
                .writes(MIPS[lvl - 1]),
            BloomStage::Up(lvl),
        );
    }
}

impl RenderSystem for BloomStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let levels = env.gpu_scene.viewport.targets.bloom_mip_levels() as usize;
        match *self {
            Self::Down(i) => i < levels,
            Self::Up(i) => (1..levels).contains(&i),
        }
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let targets = *bb.require_slot::<BloomSlot>()?;
        let info = rdg.image_info(targets.pyramid);
        let levels = info.mip_levels as usize;
        debug_assert!(
            (1..=targets.mip_slots_s.len()).contains(&levels),
            "invalid bloom mip count {levels}"
        );
        let pipes = pipelines::PostPipelines::get(env)?;
        let pyramid = BloomPyramid {
            targets,
            levels,
            m0_w: info.extent.width,
            m0_h: info.extent.height,
        };
        match *self {
            Self::Down(lvl) => pyramid.record_down(env, rdg, bb, &pipes, lvl),
            Self::Up(lvl) => {
                pyramid.record_up(rdg, &pipes, lvl);
                Ok(())
            }
        }
    }
}
