//! Far-field directional lighting, requested by either kind of screen probe.
//! A rolling world-aligned directory avoids hashing the regular volume.
use crate::{ScreenBrdf, ScreenProbeSeeds, dispatch::dispatch_64};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DirectionalCache, DispatchSize,
    DispatchSize::Groups,
    GpuSystemGraph, LightingCacheFrame, RdgBufferUsage as Buffer, RdgImageAccess as Image,
    RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem,
    layout::draw_flags::{
        PROBE_SPACING, RC_BASE_RES, RC_BUDGET, RC_LEVELS, RC_MAX_UPDATES, RC_PAGES, RC_RES,
        RC_SIDE, RC_TILE, RC_TTL,
    },
};

const CELLS: u32 = RC_SIDE * RC_SIDE * RC_SIDE * RC_LEVELS;
const BASE: u64 = (RC_BASE_RES * RC_BASE_RES) as u64;
const FINE: u64 = (RC_RES * RC_RES) as u64;
const _: () = assert!(
    RC_SIDE >= 8
        && RC_LEVELS < 16
        && BASE == 256
        && FINE == 4 * BASE
        && RC_RES == 4 * RC_TILE
        && RC_MAX_UPDATES == 4 * RC_BUDGET
        && RC_MAX_UPDATES * (RC_TTL + 1) <= RC_PAGES
        && RC_PAGES <= CELLS
        && CELLS < (1 << 24)
);
// A cell contains an independent ready handle. Each physical page has
// a free-list entry, a resolution mask and a single dense direction map.
const PAGE_BYTES: u64 = 4 + lighting_stride::RC_PAGE;
const BYTES: u64 =
    32 + CELLS as u64 * (4 + lighting_stride::RC_CELL) + RC_PAGES as u64 * PAGE_BYTES;
// Only scheduled jobs need a direction distribution and scratch space.
const UPDATES: u64 = RC_MAX_UPDATES as u64;
const QUEUE_BYTES: u64 = (32 + CELLS as u64) * 4 + UPDATES * (4 + lighting_stride::PROBE_SH);
const TILE_BYTES: u64 = 16 + UPDATES * FINE / (RC_TILE * RC_TILE) as u64 * 4;
const SCRATCH_BYTES: u64 = 2 * UPDATES * FINE * lighting_stride::RC_RAY;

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
    exitance: u64,
    brdf: u64,
    tiles: u64,
    scratch: u64,
    gbuf: u32,
    motion: u32,
    probe_count: u32,
    _pad: u32,
}
const _: () = assert!(size_of::<Push>() == 128);

#[derive(Clone, Copy)]
struct Resources {
    data: ComputeBuffer,
    work: ComputeBuffer,
    tiles: ComputeBuffer,
    scratch: ComputeBuffer,
}

#[derive(Clone, Copy)]
pub enum RadianceCache {
    Begin,
    Mark,
    Rank,
    Budget,
    Compact,
    Scatter,
    Tiles,
    Trace,
    Filter,
    Publish,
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
        let Resources {
            data,
            work,
            tiles,
            scratch,
        } = if matches!(self, Begin) {
            let data = env.compute_buffer(rdg, "DirectionalRadiance", BYTES)?;
            let work = env.compute_queue(rdg, "DirectionalQueue", QUEUE_BYTES)?;
            let tiles = env.compute_queue(rdg, "RadianceTraceTiles", TILE_BYTES)?;
            let scratch = env.compute_buffer(rdg, "RadianceScratch", SCRATCH_BYTES)?;
            if data.fresh {
                data.clear(rdg, "InitializeDirectionalRadiance");
            }
            let resources = Resources {
                data,
                work,
                tiles,
                scratch,
            };
            bb.insert_custom(resources);
            resources
        } else {
            *bb.get_custom::<Resources>()
                .context("directional cache preparation")?
        };
        let seeds = bb.get_custom::<ScreenProbeSeeds>();
        let brdf = bb.get_custom::<ScreenBrdf>();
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
        let mut pc = Push {
            camera: f.camera_buf.device_address,
            probe_count: count,
            _pad: 0,
            data: data.address,
            work: work.address,
            tiles: tiles.address,
            scratch: scratch.address,
            brdf: brdf.map_or(0, |x| x.0.address),
            probes: seeds.map_or(0, |s| s.samples.address),
            cache: world.map_or(0, |c| c.address),
            feedback: f.feedback_buf.device_address,
            vis: t.vis64_buf.device_address,
            tlas: scene.rays.surface(),
            bindings: scene.rays.bindings,
            sky_sh: scene.sky_sh_buf.device_address,
            exitance: 0,
            gbuf: bb.gbuffer_slots(rdg),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
        };
        let mut images = Vec::new();
        let access = match self {
            Begin => Write,
            Trace | Filter | Publish => Read,
            _ => Both,
        };
        let mut buffers = vec![(work.id, access)];
        if matches!(self, Begin | Rank | Compact | Publish) {
            buffers.push((data.id, Both));
        } else if matches!(self, Budget | Trace | Filter) {
            buffers.push((data.id, Read));
        }
        if matches!(self, Rank | Compact | Trace) {
            buffers.push((rdg.track_buffer(f.feedback_buf.handle), Both));
        }
        let slots = Groups([CELLS.div_ceil(128), 1, 1]);
        let (name, pipeline, size) = match self {
            Begin => {
                buffers.push((tiles.id, Write));
                ("RadianceBegin", pipes.rc_begin, slots)
            }
            Mark | Scatter => {
                if let Some(s) = seeds {
                    buffers.push((s.samples.id, Read));
                } else {
                    buffers.push((rdg.track_buffer(t.vis64_buf.handle), Read));
                    images.push(Image::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead));
                }
                let size = Groups(dispatch_64(count));
                if matches!(self, Scatter) {
                    if let Some(b) = brdf {
                        buffers.push((b.0.id, Read));
                    }
                    ("RadianceScatterBrdf", pipes.rc_scatter, size)
                } else {
                    ("RadianceMark", pipes.rc_mark, size)
                }
            }
            Rank => {
                buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
                ("RadianceRank", pipes.rc_rank, slots)
            }
            Budget => ("RadianceBudget", pipes.rc_budget, Groups([1; 3])),
            Compact => ("RadianceCompact", pipes.rc_compact, slots),
            Tiles => {
                buffers.push((tiles.id, Both));
                (
                    "RadianceBuildTiles",
                    pipes.rc_tiles,
                    Groups(dispatch_64(RC_MAX_UPDATES)),
                )
            }
            Trace => {
                buffers.push((tiles.id, Read));
                buffers.push((scratch.id, Write));
                pc.exitance = bb.read_exitance(&mut buffers)?;
                for b in [&t.vis64_buf, &t.surface_buf, &scene.sky_sh_buf] {
                    buffers.push((rdg.track_buffer(b.handle), Read));
                }
                for i in [bb.gbuf_normal, bb.gbuf_albedo, bb.motion_vectors] {
                    images.push(Image::all(i, RdgUsage::ShaderSampledRead));
                }
                env.read_clouds(bb, &mut images);
                env.secondary_reads(rdg, &mut buffers);
                if let Some(c) = world {
                    buffers.push((c.id, Read));
                }
                (
                    "RadianceTrace",
                    pipes.rc_trace,
                    DispatchSize::indirect(tiles.id),
                )
            }
            Filter => {
                buffers.push((scratch.id, Both));
                buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
                (
                    "RadianceFilter",
                    pipes.rc_filter,
                    DispatchSize::indirect(work.id),
                )
            }
            Publish => {
                buffers.push((scratch.id, Read));
                rdg.mark_external_buffer_output(data.id);
                bb.insert_custom(DirectionalCache(data));
                (
                    "RadiancePublish",
                    pipes.rc_publish,
                    DispatchSize::indirect(work.id),
                )
            }
        };
        let cmd = size.command(pipeline, &pc, matches!(self, Trace));
        rdg.add_system(name, RdgQueue::Graphics, images, buffers, cmd, false);
        Ok(())
    }
}
