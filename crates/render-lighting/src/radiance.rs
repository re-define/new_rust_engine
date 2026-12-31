//! Shared world-probe scheduler. Each instantiation owns a distinct GPU
//! directory, history, scratch space and budget. A reflection can request
//! the directional volume while the diffuse provider runs an irradiance field.
mod trace;
mod update;

use crate::gi::ScreenBrdf;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::buf::{IndirectQueueLayout, RadianceScratchLayout, RadianceVolumeLayout};
use engine_render_core::layout::draw_flags::{
    FIELD_IRR_RES, FIELD_LEVELS, FIELD_MARK_STRIDE, FIELD_RES, FIELD_SIDE, PROBE_SPACING,
    RC_BASE_RES, RC_BUDGET, RC_CONTROL_WORDS, RC_COST_BUDGET, RC_LEVELS, RC_MAX_UPDATES, RC_PAGES,
    RC_RES, RC_SIDE, RC_TILE,
};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    BufferKey, ComputeBuffer, GpuSystemGraph, IndirectMode, LightingCacheFrame, RenderBlackboard,
    RenderContext, RenderSystem, ScreenProbeSeeds,
};
use update::{AsyncStage, AsyncStageInput};

#[derive(Clone, Copy)]
struct VolumeNames {
    atlas: &'static str,
    queue: &'static str,
    tiles: &'static str,
    scratch: &'static str,
    init: &'static str,
    pending_hits: &'static str,
    shade_jobs: &'static str,
}

#[derive(Clone, Copy)]
struct Volume {
    cells: u32,
    rays: u64,
    page: u64,
    names: VolumeNames,
}

impl Volume {
    // Rank zero reserves the full requested cost before hot work is admitted.
    // When cold demand exceeds the cost budget, no hot jobs fit. Cold upgrades
    // require all cold probes plus the upgrade cost to fit, so any work beyond
    // the budget is coarse-only. A coarse ray covers four raw texels.
    const fn max_traced_rays(self) -> u64 {
        RC_MAX_UPDATES as u64 * (self.rays / 4)
    }
}

const DIRECTIONAL: Volume = Volume {
    cells: RC_SIDE * RC_SIDE * RC_SIDE * RC_LEVELS,
    rays: (RC_RES * RC_RES) as u64,
    page: lighting_stride::RC_PAGE,
    names: VolumeNames {
        atlas: "DirectionalRadiance",
        queue: "DirectionalQueue",
        tiles: "RadianceTraceTiles",
        scratch: "RadianceScratch",
        init: "InitializeDirectionalRadiance",
        pending_hits: "RadiancePendingHits",
        shade_jobs: "RadianceShadeJobs",
    },
};
const FIELD: Volume = Volume {
    cells: FIELD_SIDE * FIELD_SIDE * FIELD_SIDE * FIELD_LEVELS,
    rays: (FIELD_RES * FIELD_RES) as u64,
    page: lighting_stride::FIELD_PAGE,
    names: VolumeNames {
        atlas: "IrradianceVolume",
        queue: "IrradianceQueue",
        tiles: "IrradianceTraceTiles",
        scratch: "IrradianceScratch",
        init: "InitializeIrradianceVolume",
        pending_hits: "IrradiancePendingHits",
        shade_jobs: "IrradianceShadeJobs",
    },
};
const _: () = assert!(
    RC_BASE_RES == 2 * RC_TILE
        && RC_RES == 4 * RC_TILE
        && FIELD_RES == 2 * RC_TILE
        && FIELD_IRR_RES <= RC_TILE
        && RC_COST_BUDGET == 4 * RC_BUDGET
        && RC_MAX_UPDATES >= RC_COST_BUDGET
        && DIRECTIONAL.max_traced_rays() / (RC_TILE * RC_TILE) as u64 <= 65535
        && FIELD.max_traced_rays() / (RC_TILE * RC_TILE) as u64 <= 65535
        && RC_COST_BUDGET as u64 * lighting_stride::PROBE_SH <= DIRECTIONAL.cells as u64 * 4
        && DIRECTIONAL.cells < (1 << 24)
        && FIELD.cells < (1 << 24)
        && RC_PAGES <= DIRECTIONAL.cells
        && RC_PAGES <= FIELD.cells
);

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
engine_render_core::assert_push_abi!(Push =>
    crate::pipelines::shaders::RC_BEGIN_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_MARK_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_RANK_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_BUDGET_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_COMPACT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_SCATTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_TILES_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_FILTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_TRACE_RAYS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_FIXED_TRACE_RAYS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_NO_VM_TRACE_RAYS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_DECODE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_NO_VM_DECODE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::RC_SHADE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_BEGIN_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_MARK_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_RANK_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_COMPACT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_RELOCATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_TILES_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_FILTER_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_INTEGRATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_OCCLUSION_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_TRACE_RAYS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_FIXED_TRACE_RAYS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_NO_VM_TRACE_RAYS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_DECODE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_NO_VM_DECODE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_SHADE_HITS_COMP_PUSH_BYTES,
);

pub(crate) const fn pick<const IRRADIANCE: bool>(r: &'static str, i: &'static str) -> &'static str {
    if IRRADIANCE { i } else { r }
}

#[derive(Clone, Copy)]
struct ProbePipelines {
    begin: engine_rhi::PipelineHandle,
    mark: engine_rhi::PipelineHandle,
    rank: engine_rhi::PipelineHandle,
    budget: engine_rhi::PipelineHandle,
    compact: engine_rhi::PipelineHandle,
    guide: engine_rhi::PipelineHandle,
    tiles: engine_rhi::PipelineHandle,
    filter: engine_rhi::PipelineHandle,
    trace_rays: engine_rhi::PipelineHandle,
    fixed_trace_rays: engine_rhi::PipelineHandle,
    no_vm_trace_rays: engine_rhi::PipelineHandle,
    decode_hits: engine_rhi::PipelineHandle,
    no_vm_decode_hits: engine_rhi::PipelineHandle,
    shade_hits: engine_rhi::PipelineHandle,
}

impl ProbePipelines {
    fn get<const IRRADIANCE: bool>(env: &RenderContext) -> Result<Self> {
        let budget = crate::pipelines::ProbeBudgetPipeline::get(env)?.rc_budget;
        if IRRADIANCE {
            let p = crate::pipelines::IrradianceFieldPipelines::get(env)?;
            Ok(Self {
                begin: p.field_begin,
                mark: p.field_mark,
                rank: p.field_rank,
                budget,
                compact: p.field_compact,
                guide: p.field_relocate,
                tiles: p.field_tiles,
                filter: p.field_filter,
                trace_rays: p.field_trace_rays,
                fixed_trace_rays: p.field_fixed_trace_rays,
                no_vm_trace_rays: p.field_no_vm_trace_rays,
                decode_hits: p.field_decode_hits,
                no_vm_decode_hits: p.field_no_vm_decode_hits,
                shade_hits: p.field_shade_hits,
            })
        } else {
            let p = crate::pipelines::RadiancePipelines::get(env)?;
            Ok(Self {
                begin: p.rc_begin,
                mark: p.rc_mark,
                rank: p.rc_rank,
                budget,
                compact: p.rc_compact,
                guide: p.rc_scatter,
                tiles: p.rc_tiles,
                filter: p.rc_filter,
                trace_rays: p.rc_trace_rays,
                fixed_trace_rays: p.rc_fixed_trace_rays,
                no_vm_trace_rays: p.rc_no_vm_trace_rays,
                decode_hits: p.rc_decode_hits,
                no_vm_decode_hits: p.rc_no_vm_decode_hits,
                shade_hits: p.rc_shade_hits,
            })
        }
    }
}

#[derive(Clone, Copy)]
struct Resources<const IRRADIANCE: bool> {
    pipes: ProbePipelines,
    data: ComputeBuffer,
    work: ComputeBuffer,
    tiles: ComputeBuffer,
    scratch: ComputeBuffer,
}

impl<const IRRADIANCE: bool> engine_render_core::BlackboardSlot for Resources<IRRADIANCE> {
    type Product = crate::schedule::ProbeVolume<IRRADIANCE>;
    type Value = Self;
}

#[derive(Clone, Copy)]
struct WavefrontHits<const IRRADIANCE: bool> {
    hits_queue: ComputeBuffer,
    shade_queue: ComputeBuffer,
    max_hits: u32,
}

impl<const IRRADIANCE: bool> engine_render_core::BlackboardSlot for WavefrontHits<IRRADIANCE> {
    type Product = crate::schedule::ProbeHits<IRRADIANCE>;
    type Value = Self;
}

#[derive(Clone, Copy)]
pub(crate) enum ProbeUpdate<const IRRADIANCE: bool> {
    Begin,
    Mark,
    Rank,
    Budget,
    Compact,
    Guide,
    Tiles,
    Trace,
    Decode,
    Filter,
}

impl<const IRRADIANCE: bool> Resources<IRRADIANCE> {
    const VOLUME: Volume = if IRRADIANCE { FIELD } else { DIRECTIONAL };
    fn allocate(env: &RenderContext, rdg: &mut GpuSystemGraph) -> Result<Self> {
        let Volume {
            cells,
            rays,
            page,
            names,
            ..
        } = Self::VOLUME;
        // The directory and each physical page have a separate ready/free handle.
        let updates = u64::from(RC_MAX_UPDATES);
        let bytes = 32
            + u64::from(cells) * (4 + lighting_stride::RC_CELL)
            + u64::from(RC_PAGES) * (4 + page);
        // Only directional jobs eligible for refinement use the BRDF tail.
        let brdf_bytes = if IRRADIANCE {
            0
        } else {
            u64::from(RC_COST_BUDGET) * lighting_stride::PROBE_SH
        };
        let queue_bytes =
            (u64::from(RC_CONTROL_WORDS) + u64::from(cells) + updates) * 4 + brdf_bytes;
        let max_tiles = Self::VOLUME.max_traced_rays() / u64::from(RC_TILE * RC_TILE);
        let tile_bytes = 16 + max_tiles * 4;
        // Filtering addresses the full grid even when coarse samples are replicated.
        let scratch_bytes = updates * rays * lighting_stride::RC_RAY;
        let data = env.compute_buffer_bytes(
            rdg,
            BufferKey::<RadianceVolumeLayout>::new(names.atlas),
            bytes,
        )?;
        if data.fresh {
            data.clear(rdg, names.init);
        }
        Ok(Self {
            pipes: ProbePipelines::get::<IRRADIANCE>(env)?,
            data,
            work: env.transient_queue_bytes(
                rdg,
                BufferKey::<IndirectQueueLayout>::new(names.queue),
                queue_bytes,
            )?,
            tiles: env.transient_queue_bytes(
                rdg,
                BufferKey::<IndirectQueueLayout>::new(names.tiles),
                tile_bytes,
            )?,
            scratch: env.transient_buffer_bytes(
                rdg,
                BufferKey::<RadianceScratchLayout>::new(names.scratch),
                scratch_bytes,
            )?,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FieldAtlas {
    pub data: ComputeBuffer,
    pub jobs: ComputeBuffer,
}

impl engine_render_core::BlackboardSlot for FieldAtlas {
    type Product = engine_render_core::prod::FieldRays;
    type Value = Self;
}

impl<const IRRADIANCE: bool> RenderSystem for ProbeUpdate<IRRADIANCE> {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let requested = if IRRADIANCE {
            env.config.options.indirect == IndirectMode::Irradiance
        } else {
            env.has_demand::<engine_render_core::demand::DirectionalRadianceCacheDemand>()
        };
        requested && env.gpu_scene.world.rays.surface() != 0
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use ProbeUpdate::*;
        let res = if matches!(self, Begin) {
            let resources = Resources::<IRRADIANCE>::allocate(env, rdg)?;
            bb.insert_slot::<Resources<IRRADIANCE>>(resources);
            resources
        } else {
            *bb.require_slot::<Resources<IRRADIANCE>>()?
        };
        let seeds = bb
            .slot::<ScreenProbeSeeds>()
            .copied()
            .filter(|_| !IRRADIANCE);
        let brdf = bb.slot::<ScreenBrdf>().copied().filter(|_| !IRRADIANCE);
        let world = bb.slot::<LightingCacheFrame>().map(|f| f.cache);
        let scene = &env.gpu_scene;
        let f = env.frame_buffers();
        let t = &scene.viewport.targets;
        // An independent consumer can request the volume without running a
        // diffuse gather. Sample visible receivers directly in that case.
        let spacing = if IRRADIANCE {
            FIELD_MARK_STRIDE
        } else {
            PROBE_SPACING
        };
        let count = seeds.map_or_else(
            || t.width.div_ceil(spacing) * t.height.div_ceil(spacing),
            |s| s.count,
        );
        let pc = Push {
            camera: f.camera_buf.device_address,
            probe_count: count,
            _pad: 0,
            data: res.data.address,
            work: res.work.address,
            tiles: res.tiles.address,
            scratch: res.scratch.address,
            brdf: brdf.map_or(0, |x| x.0.address),
            probes: seeds.map_or(0, |s| s.samples.address),
            cache: world.map_or(0, |c| c.address),
            feedback: f.feedback_buf.device_address,
            vis: t.vis64_buf.device_address,
            tlas: scene.world.rays.surface(),
            bindings: scene.world.rays.bindings,
            sky_sh: 0,
            exitance: 0,
            gbuf: bb.gbuffer_slots(rdg),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
        };
        let stage = match *self {
            Trace => {
                let hits = trace::record_trace_rays(env, rdg, res, pc)?;
                bb.insert_slot::<WavefrontHits<IRRADIANCE>>(hits);
                return Ok(());
            }
            Decode => {
                let hits = *bb.require_slot::<WavefrontHits<IRRADIANCE>>()?;
                return trace::record_decode_and_shade(
                    env,
                    rdg,
                    bb,
                    trace::WavefrontDecodeInput {
                        resources: res,
                        hits,
                        pc,
                        world,
                    },
                );
            }
            Begin => AsyncStage::Begin,
            Mark => AsyncStage::Mark,
            Rank => AsyncStage::Rank,
            Budget => AsyncStage::Budget,
            Compact => AsyncStage::Compact,
            Guide => AsyncStage::Guide,
            Tiles => AsyncStage::Tiles,
            Filter => AsyncStage::Filter,
        };
        AsyncStageInput {
            stage,
            resources: res,
            pc,
            seeds,
            brdf,
        }
        .record(env, rdg, bb);
        Ok(())
    }
}
