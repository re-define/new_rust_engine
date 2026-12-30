//! Shared world-probe scheduler. Each instantiation owns a distinct GPU
//! directory, history, scratch space and budget. A reflection can request
//! the directional volume while the diffuse provider runs an irradiance field.
mod trace;

use crate::ScreenBrdf;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::dispatch::dispatch_64;
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DirectionalCache, DispatchSize,
    DispatchSize::Groups,
    GpuSystemGraph, IndirectMode, LightingCacheFrame, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage, RenderBlackboard, RenderContext, RenderSystem,
    ScreenProbeSeeds,
    layout::draw_flags::{
        FIELD_IRR_RES, FIELD_LEVELS, FIELD_MARK_STRIDE, FIELD_RES, FIELD_SIDE, PROBE_SPACING,
        RC_BASE_RES, RC_BUDGET, RC_CONTROL_WORDS, RC_COST_BUDGET, RC_LEVELS, RC_MAX_UPDATES,
        RC_PAGES, RC_RES, RC_SIDE, RC_TILE,
    },
};

#[derive(Clone, Copy)]
struct Volume {
    cells: u32,
    rays: u64,
    base_rays: u64,
    page: u64,
    prefix: [&'static str; 7],
}

const DIRECTIONAL: Volume = Volume {
    cells: RC_SIDE * RC_SIDE * RC_SIDE * RC_LEVELS,
    rays: (RC_RES * RC_RES) as u64,
    base_rays: (RC_BASE_RES * RC_BASE_RES) as u64,
    page: lighting_stride::RC_PAGE,
    prefix: [
        "DirectionalRadiance",
        "DirectionalQueue",
        "RadianceTraceTiles",
        "RadianceScratch",
        "InitializeDirectionalRadiance",
        "RadiancePendingHits",
        "RadianceShadeJobs",
    ],
};
const FIELD: Volume = Volume {
    cells: FIELD_SIDE * FIELD_SIDE * FIELD_SIDE * FIELD_LEVELS,
    rays: (FIELD_RES * FIELD_RES) as u64,
    base_rays: ((FIELD_RES / 2) * (FIELD_RES / 2)) as u64,
    page: lighting_stride::FIELD_PAGE,
    prefix: [
        "IrradianceVolume",
        "IrradianceQueue",
        "IrradianceTraceTiles",
        "IrradianceScratch",
        "InitializeIrradianceVolume",
        "IrradiancePendingHits",
        "IrradianceShadeJobs",
    ],
};
const _: () = assert!(
    RC_BASE_RES == 2 * RC_TILE
        && RC_RES == 4 * RC_TILE
        && FIELD_RES == 2 * RC_TILE
        && FIELD_IRR_RES <= RC_TILE
        && RC_COST_BUDGET == 4 * RC_BUDGET
        && RC_MAX_UPDATES >= RC_COST_BUDGET
        && RC_MAX_UPDATES * (RC_RES / RC_TILE) * (RC_RES / RC_TILE) <= 65535
        && RC_MAX_UPDATES * 10 <= DIRECTIONAL.cells
        && RC_MAX_UPDATES * 10 <= FIELD.cells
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
    crate::pipelines::shaders::FIELD_BUDGET_COMP_PUSH_BYTES,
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
        if IRRADIANCE {
            let p = crate::pipelines::IrradianceFieldPipelines::get(env)?;
            Ok(Self {
                begin: p.field_begin,
                mark: p.field_mark,
                rank: p.field_rank,
                budget: p.field_budget,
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
                budget: p.rc_budget,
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
            prefix: [atlas, queue, trace, temp, init, _, _],
            ..
        } = Self::VOLUME;
        // The directory and each physical page have a separate ready/free
        // handle. Only scheduled probes get temporary SH and ray storage.
        let updates = u64::from(RC_MAX_UPDATES);
        let bytes = 32
            + u64::from(cells) * (4 + lighting_stride::RC_CELL)
            + u64::from(RC_PAGES) * (4 + page);
        let queue_bytes = (u64::from(RC_CONTROL_WORDS) + u64::from(cells)) * 4
            + updates * (4 + lighting_stride::PROBE_SH);
        let tile_bytes = 16 + updates * rays / u64::from(RC_TILE * RC_TILE) * 4;
        // Fused `Filter` writes directly into each probe's own persistent page;
        // only the single raw-ray bank is needed (halves transient VRAM by 33.8 MiB!).
        let scratch_bytes = updates * rays * lighting_stride::RC_RAY;
        let data = env.compute_buffer_bytes(
            rdg,
            engine_render_core::BufferKey::<engine_render_core::buf::RadianceVolumeLayout>::new(
                atlas,
            ),
            bytes,
        )?;
        if data.fresh {
            data.clear(rdg, init);
        }
        Ok(Self {
            data,
            work: env.transient_queue_bytes(
                rdg,
                engine_render_core::BufferKey::<engine_render_core::buf::IndirectQueueLayout>::new(
                    queue,
                ),
                queue_bytes,
            )?,
            tiles: env.transient_queue_bytes(
                rdg,
                engine_render_core::BufferKey::<engine_render_core::buf::IndirectQueueLayout>::new(
                    trace,
                ),
                tile_bytes,
            )?,
            scratch: env.transient_buffer_bytes(
                rdg,
                engine_render_core::BufferKey::<engine_render_core::buf::RadianceScratchLayout>::new(
                    temp,
                ),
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

impl FieldAtlas {
    // Integration reads radiance rays and writes the irradiance map.
    // Occlusion reads depth and writes moments and validity. Both address
    // the same per-page allocation, so declare each read/write explicitly.
    pub(crate) fn finish(
        self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        occlusion: bool,
    ) -> Result<()> {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let feedback = &env.frame_buffers().feedback_buf;
        let mut buffers = vec![(self.data.id, Both), (self.jobs.id, Read)];
        let pipes = crate::pipelines::IrradianceFieldPipelines::get(env)?;
        let (name, kernel) = if occlusion {
            buffers.push((
                rdg.track_buffer(feedback.handle),
                Buffer::ComputeAtomicOverlap,
            ));
            ("IrradianceOcclusion", pipes.field_occlusion)
        } else {
            ("IrradianceIntegrate", pipes.field_integrate)
        };
        let pc = Push {
            work: self.jobs.address,
            data: self.data.address,
            feedback: feedback.device_address,
            ..Push::zeroed()
        };
        let cmd = DispatchSize::indirect(self.jobs.id).command(kernel, &pc, false);
        rdg.add_system(
            name,
            RdgQueue::AsyncCompute,
            Vec::new(),
            buffers,
            cmd,
            false,
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum AsyncStage {
    Begin,
    Mark,
    Rank,
    Budget,
    Compact,
    Guide,
    Tiles,
    Filter,
}

struct AsyncStageInput<const IRRADIANCE: bool> {
    stage: AsyncStage,
    resources: Resources<IRRADIANCE>,
    pipes: ProbePipelines,
    pc: Push,
    seeds: Option<ScreenProbeSeeds>,
    brdf: Option<ScreenBrdf>,
}

fn record_async_stage<const IRRADIANCE: bool>(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    input: AsyncStageInput<IRRADIANCE>,
) {
    use AsyncStage::*;
    use Buffer::{
        ComputeStorageRead as Read, ComputeStorageReadWrite as Both, ComputeStorageWrite as Write,
    };
    let AsyncStageInput {
        stage,
        resources:
            Resources {
                data,
                work,
                tiles,
                scratch,
            },
        pipes,
        pc,
        seeds,
        brdf,
    } = input;
    let f = env.frame_buffers();
    let t = &env.gpu_scene.viewport.targets;
    let mut images = Vec::new();
    let access = match stage {
        Begin => Write,
        Filter => Read,
        Guide if IRRADIANCE => Read,
        _ => Both,
    };
    let mut buffers = vec![
        (rdg.track_buffer(f.camera_buf.handle), Read),
        (work.id, access),
    ];
    let relocates = IRRADIANCE && matches!(stage, Guide);
    if relocates || matches!(stage, Begin | Rank | Compact | Filter) {
        buffers.push((data.id, Both));
    } else if matches!(stage, Budget) {
        buffers.push((data.id, Read));
    }
    if relocates || matches!(stage, Rank | Compact) {
        buffers.push((
            rdg.track_buffer(f.feedback_buf.handle),
            Buffer::ComputeAtomicOverlap,
        ));
    }
    let slots = Groups([Resources::<IRRADIANCE>::VOLUME.cells.div_ceil(128), 1, 1]);
    let probes = DispatchSize::indirect(work.id);
    let (name, pipeline, size) = match stage {
        Begin => {
            buffers.push((tiles.id, Write));
            (
                pick::<IRRADIANCE>("RadianceBegin", "IrradianceBegin"),
                pipes.begin,
                slots,
            )
        }
        Mark | Guide => {
            if let Some(s) = seeds {
                buffers.push((s.samples.id, Read));
            } else {
                buffers.push((rdg.track_buffer(t.vis64_buf.handle), Read));
                images.push(Image::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead));
            }
            let size = Groups(dispatch_64(pc.probe_count));
            if relocates {
                ("IrradianceRelocate", pipes.guide, probes)
            } else if matches!(stage, Guide) {
                if let Some(b) = brdf {
                    buffers.push((b.0.id, Read));
                }
                ("RadianceScatterBrdf", pipes.guide, size)
            } else {
                (
                    pick::<IRRADIANCE>("RadianceMark", "IrradianceMark"),
                    pipes.mark,
                    size,
                )
            }
        }
        Rank => {
            buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
            (
                pick::<IRRADIANCE>("RadianceRank", "IrradianceRank"),
                pipes.rank,
                slots,
            )
        }
        Budget => (
            pick::<IRRADIANCE>("RadianceBudget", "IrradianceBudget"),
            pipes.budget,
            Groups([1; 3]),
        ),
        Compact => (
            pick::<IRRADIANCE>("RadianceCompact", "IrradianceCompact"),
            pipes.compact,
            slots,
        ),
        Tiles => {
            buffers.push((tiles.id, Both));
            (
                pick::<IRRADIANCE>("RadianceBuildTiles", "IrradianceBuildTiles"),
                pipes.tiles,
                Groups(dispatch_64(RC_MAX_UPDATES)),
            )
        }
        Filter => {
            buffers.push((scratch.id, Read));
            buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
            rdg.mark_external_buffer_output(data.id);
            if IRRADIANCE {
                bb.insert_slot::<FieldAtlas>(FieldAtlas { data, jobs: work });
            } else {
                bb.insert_slot::<DirectionalCache>(DirectionalCache(data));
            }
            (
                pick::<IRRADIANCE>("RadianceFilter", "IrradianceFilter"),
                pipes.filter,
                probes,
            )
        }
    };
    let cmd = size.command(pipeline, &pc, false);
    rdg.add_system(name, RdgQueue::AsyncCompute, images, buffers, cmd, false);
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
        let pipes = ProbePipelines::get::<IRRADIANCE>(env)?;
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
                let hits = trace::record_trace_rays(env, rdg, res, pipes, pc)?;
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
                        pipes,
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
        record_async_stage(
            env,
            rdg,
            bb,
            AsyncStageInput {
                stage,
                resources: res,
                pipes,
                pc,
                seeds,
                brdf,
            },
        );
        Ok(())
    }
}
