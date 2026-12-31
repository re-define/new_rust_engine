//! Directional screen gather. Placement, visibility, filtering and
//! integration are independent graph nodes and have separate timings.
mod resolve;
mod wavefront;

use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::dispatch::dispatch_groups;
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DirectionalCache,
    DispatchSize::Groups,
    GpuSystemGraph, IndirectMode, LightingCacheFrame, PixelHistory, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Usage, RenderBlackboard, RenderContext,
    RenderRequests, RenderSystem, ScreenProbeSeeds,
    layout::draw_flags::{GI_BIN_COUNT, PROBE_SPACING, PROBE_TRACE_SIDE},
};
use resolve::FilterStage;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GiPush {
    pub(super) camera: u64,
    pub(super) vis: u64,
    pub(super) tlas: u64,
    pub(super) probes: u64,
    pub(super) scratch: u64,
    pub(super) cache: u64,
    pub(super) work: u64,
    pub(super) ray_lights: u64,
    pub(super) directional: u64,
    pub(super) history_src: u64,
    pub(super) history_dst: u64,
    pub(super) bindings: u64,
    pub(super) exitance: u64,
    pub(super) indirect: u32,
    pub(super) gbuf: u32,
    pub(super) noise: u32,
    pub(super) sky: u32,
    pub(super) motion: u32,
    pub(super) phase: u32,
}
engine_render_core::assert_push_abi!(GiPush =>
    crate::pipelines::shaders::GI_PLACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_MARK_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SPAWN_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_BRDF_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SCHEDULE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SCATTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FILTER_INTEGRATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FILTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_RESOLVE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_BIN_COUNT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_BIN_PREFIX_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_BIN_SCATTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_EVAL_FAR_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_PRIMARY_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_PRIMARY_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_PRIMARY_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_RESUME_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_RESUME_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_RESUME_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_BOUNCE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_BOUNCE_FIXED_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_TRACE_BOUNCE_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_DECODE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_DECODE_HITS_NO_VM_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_FIXED_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::GI_SHADE_RT_COMP_PUSH_BYTES,
);
pub(super) const RAYS: u32 = PROBE_TRACE_SIDE * PROBE_TRACE_SIDE;
const _: () = assert!(PROBE_SPACING == 16 && RAYS == 64);

/// Optional distribution column. Other seed providers may omit it. Each
/// entry contains three-band diffuse moments for one receiver footprint.
#[derive(Clone, Copy)]
pub(crate) struct ScreenBrdf(pub(crate) ComputeBuffer);

impl engine_render_core::BlackboardSlot for ScreenBrdf {
    type Product = engine_render_core::prod::GiSeeds;
    type Value = Self;
}

#[derive(Clone, Copy)]
pub(super) struct GiResources {
    pub(super) seeds: ScreenProbeSeeds,
    pub(super) brdf: ComputeBuffer,
    pub(super) atlas: PixelHistory,
    pub(super) filtered: ComputeBuffer,
    pub(super) pixels: PixelHistory,
    pub(super) scratch: ComputeBuffer,
    pub(super) work: ComputeBuffer,
    pub(super) bounces: ComputeBuffer,
    pub(super) shade_jobs: Option<ComputeBuffer>,
    pub(super) rays: ComputeBuffer,
}

impl engine_render_core::BlackboardSlot for GiResources {
    type Product = engine_render_core::prod::GiResources;
    type Value = Self;
}

#[derive(Clone, Copy)]
pub(crate) enum Gi12 {
    Prepare,
    Place,
    Mark,
    Spawn,
    ProjectBrdf,
    Schedule,
    Trace,
    Bounce,
    Scatter,
    Filter1,
    Filter2,
    Filter3,
    Resolve,
}

pub(crate) fn diffuse_guide(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    buffers: &mut Vec<(engine_render_core::RdgBufferId, Buffer)>,
) -> Result<u64> {
    if !env.has_demand::<engine_render_core::demand::DiffuseHitGuideDemand>() {
        return Ok(0);
    }
    let t = &env.gpu_scene.viewport.targets;
    let guide = env.transient_buffer_typed(
        rdg,
        engine_render_core::buf::DIFFUSE_HIT_GUIDE,
        u64::from(t.width) * u64::from(t.height),
    )?;
    buffers.push((guide.id, Buffer::ComputeStorageWrite));
    bb.insert_slot::<engine_render_core::DiffuseSignal>(engine_render_core::DiffuseSignal(guide));
    Ok(guide.address)
}

struct ProbeLayout {
    tiles: u32,
    count: u32,
    jobs: u64,
    hardware_jobs: u64,
}

impl ProbeLayout {
    // gi_bin_rays.slang scans 4 x 4 spatial tiles and 64 octahedral cones.
    const BIN_HEADER_BYTES: u64 = GI_BIN_COUNT as u64 * 4;

    fn new(w: u32, h: u32, surface_tlas: u64) -> Result<Self> {
        let tiles = u64::from(w.div_ceil(PROBE_SPACING)) * u64::from(h.div_ceil(PROBE_SPACING));
        let count = tiles + tiles / 2;
        anyhow::ensure!(
            (1..=1 << 23).contains(&count),
            "screen probe count {count} for {w}x{h} outside packed ray format"
        );
        let jobs = count * u64::from(RAYS);
        Ok(Self {
            tiles: tiles as u32,
            count: count as u32,
            jobs,
            hardware_jobs: if surface_tlas == 0 { 0 } else { jobs },
        })
    }

    fn atlas_bytes(&self) -> u64 {
        16 + u64::from(self.count) * lighting_stride::DIRECTION_TILE
    }

    fn scratch_bytes(&self, wavefront: bool) -> u64 {
        let atlas = self.atlas_bytes();
        if wavefront {
            atlas.max(Self::BIN_HEADER_BYTES + self.jobs * 4)
        } else {
            atlas
        }
    }

    // Only the trace stage knows whether a directional volume was
    // published. cs_trace_primary checks this address before appending.
    fn far_queue_bytes(jobs: u64, directional: u64) -> u64 {
        if directional == 0 { 16 } else { 16 + jobs * 4 }
    }
}

fn prepare(env: &RenderContext, rdg: &mut GpuSystemGraph, bb: &mut RenderBlackboard) -> Result<()> {
    let t = &env.gpu_scene.viewport.targets;
    let layout = ProbeLayout::new(t.width, t.height, env.gpu_scene.world.rays.surface())?;
    let ProbeLayout {
        tiles,
        count,
        jobs,
        hardware_jobs,
    } = layout;
    let slots = u64::from(count);
    // One contiguous span per tile and a single adaptive allocation head.
    let directory = u64::from(tiles) * 8 + 4;
    let samples = env.transient_buffer_bytes(
        rdg,
        engine_render_core::buf::GI_PROBES,
        slots * lighting_stride::PROBE + directory,
    )?;
    let brdf = env.transient_buffer_typed(rdg, engine_render_core::buf::GI_BRDF, slots)?;
    let bytes = layout.atlas_bytes();
    // The filtered directional atlas guides the next distribution.
    // Only the pixel history accumulates lighting across frames.
    let atlas = env.compute_history_bytes(
        rdg,
        engine_render_core::HistorySignal::Indirect,
        engine_render_core::buf::GI_ATLAS,
        bytes,
    )?;
    let filtered = env.transient_buffer_bytes(rdg, engine_render_core::buf::GI_FILTERED, bytes)?;
    let pixels = env.pixel_history_typed(
        rdg,
        engine_render_core::HistorySignal::Indirect,
        engine_render_core::buf::GI_PIXELS,
    )?;
    // Spawn consumes adaptive candidates before ray binning. Primary trace consumes
    // the sorted indices before Filter1 overwrites scratch with directional tiles.
    let scratch = env.transient_buffer_bytes(
        rdg,
        engine_render_core::buf::GI_SCRATCH,
        layout.scratch_bytes(wavefront::enabled(env)),
    )?;
    let work =
        env.transient_queue_bytes(rdg, engine_render_core::buf::GI_RAY_QUEUE, 16 + jobs * 4)?;
    // Only USE_RAY_QUERY appends bounces or shade jobs. cs_place still
    // initializes the indirect bounce header for a screen-only trace.
    let bounces = env.transient_queue_bytes(
        rdg,
        engine_render_core::buf::GI_BOUNCE_QUEUE,
        16 + hardware_jobs * lighting_stride::BOUNCE_JOB,
    )?;
    let shade_jobs = if hardware_jobs == 0 {
        None
    } else {
        Some(env.transient_queue_bytes(
            rdg,
            engine_render_core::buf::GI_SHADE_QUEUE,
            16 + hardware_jobs * lighting_stride::GI_SHADE_JOB,
        )?)
    };
    let rays = env.transient_buffer_typed(rdg, engine_render_core::buf::GI_RAY_LIGHTS, jobs)?;
    bb.insert_slot::<GiResources>(GiResources {
        seeds: ScreenProbeSeeds { samples, count },
        brdf,
        atlas,
        filtered,
        pixels,
        scratch,
        work,
        bounces,
        shade_jobs,
        rays,
    });
    Ok(())
}

impl GiResources {
    fn base_push(
        &self,
        env: &RenderContext,
        rdg: &GpuSystemGraph,
        bb: &RenderBlackboard,
    ) -> GiPush {
        let scene = &env.gpu_scene;
        let fb = env.frame_buffers();
        let t = &scene.viewport.targets;
        let far = bb.slot::<DirectionalCache>().map(|f| f.0);
        let cache = bb.slot::<LightingCacheFrame>().map(|f| f.cache);
        GiPush {
            camera: fb.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            tlas: scene.world.rays.surface(),
            probes: self.seeds.samples.address,
            scratch: self.scratch.address,
            work: self.work.address,
            ray_lights: self.rays.address,
            cache: cache.map_or(0, |b| b.address),
            directional: far.map_or(0, |b| b.address),
            bindings: scene.world.rays.bindings,
            history_src: 0,
            history_dst: 0,
            exitance: 0,
            indirect: rdg.image_info(bb.raw_indirect).storage_slot,
            gbuf: bb.gbuffer_slots(rdg),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            noise: scene.shared.lighting_luts.blue_noise,
            sky: u32::MAX,
            phase: 0,
        }
    }
}

#[derive(Clone, Copy)]
enum PlacementStage {
    Place,
    Mark,
    Spawn,
    ProjectBrdf,
}

fn record_placement(
    stage: PlacementStage,
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    res: GiResources,
    mut pc: GiPush,
) -> Result<()> {
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    use PlacementStage::*;
    let GiResources {
        seeds,
        brdf,
        pixels,
        scratch,
        work,
        bounces,
        ..
    } = res;
    let ScreenProbeSeeds {
        samples: probes,
        count,
    } = seeds;
    let scene = &env.gpu_scene;
    let fb = env.frame_buffers();
    let t = &scene.viewport.targets;
    let pipes = crate::pipelines::Gi12Pipelines::get(env)?;
    let mut images = Vec::new();
    let mut buffers = vec![(rdg.track_buffer(fb.camera_buf.handle), Read)];
    if matches!(stage, Place | Mark | ProjectBrdf) {
        if matches!(stage, ProjectBrdf) {
            images.push(Image::all(bb.motion_vectors, Usage::ShaderSampledRead));
        }
        images.extend([
            Image::all(bb.gbuf_normal, Usage::ShaderSampledRead),
            Image::all(bb.gbuf_albedo, Usage::ShaderSampledRead),
        ]);
        buffers.extend([
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(t.surface_buf.handle), Read),
            (
                rdg.track_buffer(scene.world.material_table_buf.handle),
                Read,
            ),
        ]);
    }
    if matches!(stage, Mark | Spawn) {
        buffers.extend([
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ),
            (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
        ]);
    }
    let (name, pipeline, size) = match stage {
        Place => {
            pc.scratch = bounces.address;
            buffers.extend([(probes.id, Write), (work.id, Write), (bounces.id, Write)]);
            let tiles = [
                t.width.div_ceil(PROBE_SPACING * 8),
                t.height.div_ceil(PROBE_SPACING * 8),
                1,
            ];
            ("GiPlaceUniform", pipes.gi_place, Groups(tiles))
        }
        Mark | Spawn => {
            // Mark and spawn process eight uniform tiles per 64-lane group.
            let tile_count = t.width.div_ceil(PROBE_SPACING) * t.height.div_ceil(PROBE_SPACING);
            let adaptive = Groups(dispatch_groups(tile_count.div_ceil(8)));
            if matches!(stage, Mark) {
                buffers.extend([(probes.id, Read), (scratch.id, Write)]);
                ("GiMarkAdaptive", pipes.gi_mark, adaptive)
            } else {
                buffers.extend([(scratch.id, Read), (probes.id, Both)]);
                ("GiSpawnAdaptive", pipes.gi_spawn, adaptive)
            }
        }
        ProjectBrdf => {
            pc.ray_lights = brdf.address;
            buffers.extend([(probes.id, Both), (brdf.id, Write)]);
            if let Some(old) = pixels.previous {
                pc.history_src = old.address;
                buffers.push((old.id, Read));
            }
            // neighborSH evaluates historyLighting before checking historySrc.
            buffers.push((rdg.track_buffer(fb.world_light_grid.handle), Read));
            bb.insert_slot::<ScreenProbeSeeds>(seeds);
            bb.insert_slot::<ScreenBrdf>(ScreenBrdf(brdf));
            (
                "GiProjectBrdf",
                pipes.gi_brdf,
                Groups(dispatch_groups(count)),
            )
        }
    };
    let cmd = size.command(pipeline, &pc, false);
    rdg.add_system(name, RdgQueue::AsyncCompute, images, buffers, cmd, false);
    Ok(())
}

fn record_schedule(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &RenderBlackboard,
    res: GiResources,
    mut pc: GiPush,
) -> Result<()> {
    use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
    let GiResources {
        seeds: ScreenProbeSeeds {
            samples: probes,
            count,
        },
        brdf,
        atlas,
        work,
        ..
    } = res;
    let fb = env.frame_buffers();
    let pipes = crate::pipelines::Gi12Pipelines::get(env)?;
    pc.ray_lights = brdf.address;
    let mut buffers = vec![
        (rdg.track_buffer(fb.camera_buf.handle), Read),
        (
            rdg.track_buffer(fb.feedback_buf.handle),
            Buffer::ComputeAtomicOverlap,
        ),
        (rdg.track_buffer(fb.vis_frame_buf.handle), Read),
        (rdg.track_buffer(fb.world_light_grid.handle), Read),
        (brdf.id, Read),
        (probes.id, Both),
        (work.id, Both),
    ];
    if let Some(far) = bb.slot::<DirectionalCache>() {
        buffers.push((far.0.id, Read));
    }
    if let Some(prev) = atlas.previous {
        pc.history_src = prev.address;
        buffers.push((prev.id, Read));
    }
    let cmd = Groups(dispatch_groups(count)).command(pipes.gi_schedule, &pc, false);
    rdg.add_system(
        "GiScheduleRays",
        RdgQueue::Graphics,
        vec![Image::all(bb.motion_vectors, Usage::ShaderSampledRead)],
        buffers,
        cmd,
        false,
    );
    Ok(())
}

impl RenderSystem for Gi12 {
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        if r.config.options.indirect == IndirectMode::Gi12 {
            if matches!(self, Self::Trace | Self::Bounce) {
                r.surface_queries();
                r.diffuse_exitance();
            }
            if matches!(self, Self::Trace | Self::Schedule | Self::Resolve) {
                r.lighting_cache(r.config.options.radiance_cache);
            }
            if matches!(
                self,
                Self::ProjectBrdf | Self::Schedule | Self::Trace | Self::Bounce | Self::Resolve
            ) {
                r.occluder_revisions();
            }
        }
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.indirect == IndirectMode::Gi12
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use Gi12::*;
        if matches!(self, Prepare) {
            return prepare(env, rdg, bb);
        }
        let res = *bb.require_slot::<GiResources>()?;
        let pc = res.base_push(env, rdg, bb);
        match *self {
            Prepare => unreachable!(),
            Place => record_placement(PlacementStage::Place, env, rdg, bb, res, pc),
            Mark => record_placement(PlacementStage::Mark, env, rdg, bb, res, pc),
            Spawn => record_placement(PlacementStage::Spawn, env, rdg, bb, res, pc),
            ProjectBrdf => record_placement(PlacementStage::ProjectBrdf, env, rdg, bb, res, pc),
            Schedule => record_schedule(env, rdg, bb, res, pc),
            Trace | Bounce => {
                wavefront::record_trace(matches!(self, Bounce), env, rdg, bb, res, pc)
            }
            Scatter => resolve::record_filter(FilterStage::Scatter, env, rdg, res, pc),
            Filter1 => resolve::record_filter(FilterStage::Filter1, env, rdg, res, pc),
            Filter2 => resolve::record_filter(FilterStage::Filter2, env, rdg, res, pc),
            Filter3 => resolve::record_filter(FilterStage::Filter3, env, rdg, res, pc),
            Resolve => resolve::record_screen_resolve(env, rdg, bb, res, pc),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_trace_keeps_primary_capacity_without_hardware_payloads() -> Result<()> {
        for (w, h) in [(1u32, 1u32), (17, 39), (1920, 1080), (3840, 2160)] {
            let tiles = w.div_ceil(16) * h.div_ceil(16);
            let expected = u64::from(tiles + tiles / 2) * 64;
            for tlas in [0, 0x1000, 0, 0x2000] {
                let layout = ProbeLayout::new(w, h, tlas)?;
                assert_eq!(layout.jobs, expected);
                assert_eq!(layout.hardware_jobs, if tlas == 0 { 0 } else { expected });
                if tlas != 0 {
                    for directional in [0x3000, 0, 0x4000] {
                        let bytes = ProbeLayout::far_queue_bytes(layout.jobs, directional);
                        assert_eq!(
                            bytes,
                            if directional == 0 {
                                16
                            } else {
                                16 + expected * 4
                            }
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn scratch_holds_bins_and_sorted_slots_at_tiny_and_normal_extents() -> Result<()> {
        // A one-tile atlas alone is smaller than the histogram, even before the
        // first sorted slot. With ten tiles, sorted indices fit exactly.
        let tiny = ProbeLayout::new(1, 1, 0x1000)?;
        assert_eq!(tiny.scratch_bytes(true), 4352);
        assert!(tiny.scratch_bytes(false) < ProbeLayout::BIN_HEADER_BYTES);
        let boundary = ProbeLayout::new(160, 1, 0x1000)?;
        assert_eq!(boundary.scratch_bytes(true), 7936);
        assert_eq!(boundary.scratch_bytes(false), boundary.scratch_bytes(true));
        let normal = ProbeLayout::new(1920, 1080, 0x1000)?;
        assert_eq!(normal.scratch_bytes(true), normal.atlas_bytes());
        Ok(())
    }

    #[test]
    fn probe_capacity_rejects_grid_overflow_before_packing() -> Result<()> {
        let last = (1 << 24) / 3;
        assert_eq!(ProbeLayout::new(last * 16, 1, 1)?.count, (1 << 23) - 1);
        for (w, h) in [(0, 1), (last * 16 + 1, 1), (u32::MAX, u32::MAX)] {
            assert!(ProbeLayout::new(w, h, 0).is_err());
        }
        Ok(())
    }
}
