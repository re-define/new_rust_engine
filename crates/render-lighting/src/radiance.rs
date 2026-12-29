//! Shared world-probe scheduler. Each instantiation owns a distinct GPU
//! directory, history, scratch space and budget. A reflection can request
//! the directional volume while the diffuse provider runs an irradiance field.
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
    crate::pipelines::shaders::RC_DECODE_HITS_COMP_PUSH_BYTES,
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
    crate::pipelines::shaders::FIELD_DECODE_HITS_COMP_PUSH_BYTES,
    crate::pipelines::shaders::FIELD_SHADE_HITS_COMP_PUSH_BYTES,
);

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
pub(crate) enum ProbeUpdate<const IRRADIANCE: bool> {
    Begin,
    Mark,
    Rank,
    Budget,
    Compact,
    Guide,
    Tiles,
    Trace,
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
            buffers.push((rdg.track_buffer(feedback.handle), Both));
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
        use Buffer::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        use ProbeUpdate::*;
        let Resources {
            data,
            work,
            tiles,
            scratch,
        } = if matches!(self, Begin) {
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
        let rc_pipes = if !IRRADIANCE {
            Some(crate::pipelines::RadiancePipelines::get(env)?)
        } else {
            None
        };
        let field_pipes = if IRRADIANCE {
            Some(crate::pipelines::IrradianceFieldPipelines::get(env)?)
        } else {
            None
        };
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
        let sky = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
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
            tlas: scene.world.rays.surface(),
            bindings: scene.world.rays.bindings,
            sky_sh: sky.sky_sh_bda,
            exitance: 0,
            gbuf: bb.gbuffer_slots(rdg),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
        };
        if matches!(self, Trace) {
            // 3-stage wavefront RadianceTrace:
            // 1) Primary RayQuery only (resolves ~30% sky misses & field backfaces immediately)
            // 2) Pure-compute hit decode + screen/WorldCache resolve (0 RayQuery VGPRs)
            // 3) Compacted uncached diffuse hit lighting + shadowRay (100% active lanes)
            let vol = Resources::<IRRADIANCE>::VOLUME;
            let max_hits = u64::from(RC_MAX_UPDATES) * vol.base_rays
                + u64::from(RC_COST_BUDGET / 3 + 1) * (vol.rays - vol.base_rays);
            let hits_queue = env.transient_queue_bytes(
                rdg,
                engine_render_core::BufferKey::<engine_render_core::buf::IndirectQueueLayout>::new(
                    vol.prefix[5],
                ),
                16 + max_hits * lighting_stride::RC_PENDING_HIT,
            )?;
            let shade_queue = env.transient_queue_bytes(
                rdg,
                engine_render_core::BufferKey::<engine_render_core::buf::IndirectQueueLayout>::new(
                    vol.prefix[6],
                ),
                16 + max_hits * lighting_stride::RC_SHADE_JOB,
            )?;
            pc.probes = hits_queue.address;
            pc.brdf = shade_queue.address;
            pc.probe_count = u32::try_from(max_hits)?;

            env.reset_indirect_queues(
                rdg,
                if IRRADIANCE {
                    "ResetIrradianceQueues"
                } else {
                    "ResetRadianceQueues"
                },
                RdgQueue::Graphics,
                &[hits_queue, shade_queue],
            )?;

            // Stage 1: Trace primary rays.
            let mut trace_bufs = vec![
                (rdg.track_buffer(f.camera_buf.handle), Read),
                (work.id, Read),
                (data.id, Read),
                (tiles.id, Read),
                (scratch.id, Write),
                (hits_queue.id, Both),
                (
                    rdg.track_buffer(f.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ),
            ];
            env.secondary_reads(rdg, &mut trace_bufs);
            let (trace_name, trace_pipe) = if IRRADIANCE {
                (
                    "IrradianceTrace",
                    field_pipes.as_ref().unwrap().field_trace_rays,
                )
            } else {
                ("RadianceTrace", rc_pipes.as_ref().unwrap().rc_trace_rays)
            };
            rdg.add_system(
                trace_name,
                RdgQueue::Graphics,
                Vec::new(),
                trace_bufs,
                DispatchSize::indirect(tiles.id).command(trace_pipe, &pc, true),
                false,
            );

            // Stage 2: Pure-compute decode + Screen/WorldCache resolve.
            let mut decode_imgs = Vec::new();
            for i in [bb.gbuf_normal, bb.gbuf_albedo, bb.motion_vectors] {
                decode_imgs.push(Image::all(i, RdgUsage::ShaderSampledRead));
            }
            let mut decode_bufs = vec![
                (rdg.track_buffer(f.camera_buf.handle), Read),
                (work.id, Read),
                (data.id, Read),
                (hits_queue.id, Read),
                (shade_queue.id, Both),
                (scratch.id, Both),
                (
                    rdg.track_buffer(f.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ),
                (sky.sky_sh_id, Read),
            ];
            pc.exitance = bb.read_exitance(&mut decode_bufs)?;
            for b in [&t.vis64_buf, &t.surface_buf] {
                decode_bufs.push((rdg.track_buffer(b.handle), Read));
            }
            if let Some(c) = world {
                decode_bufs.push((c.id, Read));
            }
            env.secondary_reads(rdg, &mut decode_bufs);
            let (decode_name, decode_pipe) = if IRRADIANCE {
                (
                    "IrradianceDecodeHits",
                    field_pipes.as_ref().unwrap().field_decode_hits,
                )
            } else {
                (
                    "RadianceDecodeHits",
                    rc_pipes.as_ref().unwrap().rc_decode_hits,
                )
            };
            rdg.add_system(
                decode_name,
                RdgQueue::Graphics,
                decode_imgs,
                decode_bufs,
                DispatchSize::indirect(hits_queue.id).command(decode_pipe, &pc, false),
                false,
            );

            // Stage 3: Compacted uncached diffuse hit shading + shadowRay.
            let mut shade_imgs = Vec::new();
            env.read_clouds(bb, &mut shade_imgs);
            let mut shade_bufs = vec![
                (rdg.track_buffer(f.camera_buf.handle), Read),
                (rdg.track_buffer(f.atmosphere_buf.handle), Read),
                (work.id, Read),
                (shade_queue.id, Read),
                (scratch.id, Both),
                (
                    rdg.track_buffer(f.feedback_buf.handle),
                    Buffer::ComputeAtomicOverlap,
                ),
                (sky.sky_sh_id, Read),
            ];
            env.secondary_reads(rdg, &mut shade_bufs);
            let (shade_name, shade_pipe) = if IRRADIANCE {
                (
                    "IrradianceShadeHits",
                    field_pipes.as_ref().unwrap().field_shade_hits,
                )
            } else {
                (
                    "RadianceShadeHits",
                    rc_pipes.as_ref().unwrap().rc_shade_hits,
                )
            };
            rdg.add_system(
                shade_name,
                RdgQueue::Graphics,
                shade_imgs,
                shade_bufs,
                DispatchSize::indirect(shade_queue.id).command(shade_pipe, &pc, true),
                false,
            );
            return Ok(());
        }

        let mut images = Vec::new();
        let access = match self {
            Begin => Write,
            Filter => Read,
            Guide if IRRADIANCE => Read,
            _ => Both,
        };
        let mut buffers = vec![
            (rdg.track_buffer(f.camera_buf.handle), Read),
            (work.id, access),
        ];
        let relocates = IRRADIANCE && matches!(self, Guide);
        if relocates || matches!(self, Begin | Rank | Compact | Filter) {
            buffers.push((data.id, Both));
        } else if matches!(self, Budget) {
            buffers.push((data.id, Read));
        }
        if relocates || matches!(self, Rank | Compact) {
            buffers.push((
                rdg.track_buffer(f.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ));
        }
        let slots = Groups([Resources::<IRRADIANCE>::VOLUME.cells.div_ceil(128), 1, 1]);
        let probes = DispatchSize::indirect(work.id);
        let (name, pipeline, size) = match self {
            Trace => unreachable!(),
            Begin => {
                buffers.push((tiles.id, Write));
                if IRRADIANCE {
                    (
                        "IrradianceBegin",
                        field_pipes.as_ref().unwrap().field_begin,
                        slots,
                    )
                } else {
                    ("RadianceBegin", rc_pipes.as_ref().unwrap().rc_begin, slots)
                }
            }
            Mark | Guide => {
                if let Some(s) = seeds {
                    buffers.push((s.samples.id, Read));
                } else {
                    buffers.push((rdg.track_buffer(t.vis64_buf.handle), Read));
                    images.push(Image::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead));
                }
                let size = Groups(dispatch_64(count));
                if relocates {
                    (
                        "IrradianceRelocate",
                        field_pipes.as_ref().unwrap().field_relocate,
                        probes,
                    )
                } else if matches!(self, Guide) {
                    if let Some(b) = brdf {
                        buffers.push((b.0.id, Read));
                    }
                    (
                        "RadianceScatterBrdf",
                        rc_pipes.as_ref().unwrap().rc_scatter,
                        size,
                    )
                } else if IRRADIANCE {
                    (
                        "IrradianceMark",
                        field_pipes.as_ref().unwrap().field_mark,
                        size,
                    )
                } else {
                    ("RadianceMark", rc_pipes.as_ref().unwrap().rc_mark, size)
                }
            }
            Rank => {
                buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
                if IRRADIANCE {
                    (
                        "IrradianceRank",
                        field_pipes.as_ref().unwrap().field_rank,
                        slots,
                    )
                } else {
                    ("RadianceRank", rc_pipes.as_ref().unwrap().rc_rank, slots)
                }
            }
            Budget if IRRADIANCE => (
                "IrradianceBudget",
                field_pipes.as_ref().unwrap().field_budget,
                Groups([1; 3]),
            ),
            Budget => (
                "RadianceBudget",
                rc_pipes.as_ref().unwrap().rc_budget,
                Groups([1; 3]),
            ),
            Compact if IRRADIANCE => (
                "IrradianceCompact",
                field_pipes.as_ref().unwrap().field_compact,
                slots,
            ),
            Compact => (
                "RadianceCompact",
                rc_pipes.as_ref().unwrap().rc_compact,
                slots,
            ),
            Tiles => {
                buffers.push((tiles.id, Both));
                let size = Groups(dispatch_64(RC_MAX_UPDATES));
                if IRRADIANCE {
                    (
                        "IrradianceBuildTiles",
                        field_pipes.as_ref().unwrap().field_tiles,
                        size,
                    )
                } else {
                    (
                        "RadianceBuildTiles",
                        rc_pipes.as_ref().unwrap().rc_tiles,
                        size,
                    )
                }
            }
            Filter => {
                buffers.push((scratch.id, Read));
                buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
                rdg.mark_external_buffer_output(data.id);
                if IRRADIANCE {
                    bb.insert_slot::<FieldAtlas>(FieldAtlas { data, jobs: work });
                    (
                        "IrradianceFilter",
                        field_pipes.as_ref().unwrap().field_filter,
                        probes,
                    )
                } else {
                    bb.insert_slot::<DirectionalCache>(DirectionalCache(data));
                    (
                        "RadianceFilter",
                        rc_pipes.as_ref().unwrap().rc_filter,
                        probes,
                    )
                }
            }
        };
        let cmd = size.command(pipeline, &pc, false);
        let queue = if matches!(
            self,
            Begin | Mark | Rank | Budget | Compact | Guide | Tiles | Filter
        ) {
            RdgQueue::AsyncCompute
        } else {
            RdgQueue::Graphics
        };
        rdg.add_system(name, queue, images, buffers, cmd, false);
        Ok(())
    }
}
