//! Far-field directional lighting, requested by either kind of screen probe.
//! A rolling world-aligned directory avoids hashing the regular volume.
use crate::{ScreenProbeSeeds, dispatch::dispatch_64};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, DirectionalCache, DispatchSize,
    DispatchSize::Groups,
    GpuSystemGraph, LightingCacheFrame, RdgBufferUsage as Buffer, RdgImageAccess as Image,
    RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem,
    layout::draw_flags::{
        PROBE_SPACING, RC_BASE_RES, RC_BUDGET, RC_LEVELS, RC_PAGES, RC_REFINEMENTS, RC_RES, RC_SIDE,
    },
};

const CELLS: u32 = RC_SIDE * RC_SIDE * RC_SIDE * RC_LEVELS;
const BASE: u64 = (RC_BASE_RES * RC_BASE_RES) as u64;
const FINE: u64 = (RC_RES * RC_RES) as u64;
const _: () = assert!(
    RC_SIDE >= 8
        && RC_LEVELS < 16
        && BASE == 64
        && FINE == 16 * BASE
        && RC_BUDGET <= 65535
        && RC_PAGES <= CELLS
        && RC_REFINEMENTS >= 4
        && RC_REFINEMENTS.is_multiple_of(4)
        && RC_REFINEMENTS <= 64
);
// A real spatial directory, independent of the bounded radiance allocation.
// Per page: one free-list entry, base and fine rays plus a stamp per 4x4 block.
const PAGE_BYTES: u64 = 4 + (BASE + FINE) * 12 + BASE * 4;
const BYTES: u64 = 32 + CELLS as u64 * (4 + 32) + RC_PAGES as u64 * PAGE_BYTES;
const QUEUE_BYTES: u64 = (32 + CELLS as u64 + RC_BUDGET as u64) * 4;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Push {
    camera: u64,
    data: u64,
    work: u64,
    probes: u64,
    cache: u64,
    feedback: u64,
    vis: u64,
    tlas: u64,
    bindings: u64,
    sky_sh: u64,
    direct: u32,
    normal: u32,
    albedo: u32,
    motion: u32,
    probe_count: u32,
    _pad: u32,
}
const _: () = assert!(size_of::<Push>() == 104);

#[derive(Clone, Copy)]
struct Resources {
    data: ComputeBuffer,
    work: ComputeBuffer,
}

#[derive(Clone, Copy)]
pub enum RadianceCache {
    Begin,
    Mark,
    Rank,
    Budget,
    Compact,
    Trace,
}

impl RenderSystem for RadianceCache {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.lighting.directional && env.gpu_scene.rays.surface() != 0
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Buffer::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        use RadianceCache::*;
        let Resources { data, work } = if matches!(self, Begin) {
            let data = env.compute_buffer(rdg, "DirectionalRadiance", BYTES)?;
            let work = env.compute_queue(rdg, "DirectionalQueue", QUEUE_BYTES)?;
            if data.fresh {
                data.clear(rdg, "InitializeDirectionalRadiance");
            }
            let resources = Resources { data, work };
            bb.insert_custom(resources);
            resources
        } else {
            *bb.get_custom::<Resources>()
                .context("directional cache preparation")?
        };
        let seeds = bb.get_custom::<ScreenProbeSeeds>();
        let world = bb.get_custom::<LightingCacheFrame>().map(|f| f.cache);
        let scene = &env.gpu_scene;
        let f = env.frame_buffers();
        let t = &scene.targets;
        let pipes = &scene.pipelines;
        // An independent consumer can request the volume without running a
        // diffuse gather. Sample visible receivers directly in that case.
        let count = seeds.map_or_else(
            || t.width.div_ceil(PROBE_SPACING) * t.height.div_ceil(PROBE_SPACING),
            |s| s.count,
        );
        let pc = Push {
            camera: f.camera_buf.device_address,
            probe_count: count,
            _pad: 0,
            data: data.address,
            work: work.address,
            probes: seeds.map_or(0, |s| s.samples.address),
            cache: world.map_or(0, |c| c.address),
            feedback: f.feedback_buf.device_address,
            vis: t.vis64_buf.device_address,
            tlas: scene.rays.surface(),
            bindings: scene.rays.bindings,
            sky_sh: scene.sky_sh_buf.device_address,
            direct: rdg.image_info(bb.raw_direct).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
        };
        let mut images = Vec::new();
        let access = match self {
            Begin => Write,
            Trace => Read,
            _ => Both,
        };
        let mut buffers = vec![(work.id, access)];
        if matches!(self, Begin | Rank | Compact | Trace) {
            buffers.push((data.id, Both));
        }
        if matches!(self, Rank | Compact | Trace) {
            buffers.push((rdg.track_buffer(f.feedback_buf.handle), Both));
        }
        let slots = Groups([CELLS.div_ceil(128), 1, 1]);
        let (name, pipeline, size) = match self {
            Begin => ("RadianceBegin", pipes.rc_begin, slots),
            Mark => {
                if let Some(s) = seeds {
                    buffers.push((s.samples.id, Read));
                } else {
                    buffers.push((rdg.track_buffer(t.vis64_buf.handle), Read));
                    images.push(Image::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead));
                }
                ("RadianceMark", pipes.rc_mark, Groups(dispatch_64(count)))
            }
            Rank => {
                buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
                ("RadianceRank", pipes.rc_rank, slots)
            }
            Budget => {
                buffers.push((data.id, Read));
                ("RadianceBudget", pipes.rc_budget, Groups([1; 3]))
            }
            Compact => ("RadianceCompact", pipes.rc_compact, slots),
            Trace => {
                for b in [&t.vis64_buf, &t.surface_buf, &scene.sky_sh_buf] {
                    buffers.push((rdg.track_buffer(b.handle), Read));
                }
                for i in [
                    bb.raw_direct,
                    bb.gbuf_normal,
                    bb.gbuf_albedo,
                    bb.motion_vectors,
                ] {
                    images.push(Image::all(i, RdgUsage::ShaderSampledRead));
                }
                env.read_clouds(bb, &mut images);
                env.secondary_reads(rdg, &mut buffers);
                if let Some(c) = world {
                    buffers.push((c.id, Read));
                }
                rdg.mark_external_buffer_output(data.id);
                bb.insert_custom(DirectionalCache(data));
                (
                    "RadianceTrace",
                    pipes.rc_trace,
                    DispatchSize::indirect(work.id),
                )
            }
        };
        let cmd = size.command(pipeline, &pc, matches!(self, Trace));
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
