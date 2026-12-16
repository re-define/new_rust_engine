//! Candidate lists and per-receiver direct lighting. Guide allocation and
//! visibility history publication are independent render systems.
mod resample;
pub use resample::ResampleLocalLights;

use crate::{WorldVisibility, light_guide::uses_light_guide};
use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    ComputeBuffer, DiffuseExitance, DispatchSize, FilteredShadow, GpuCommand, GpuSystemGraph,
    PixelHistory, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage, RenderBlackboard,
    RenderContext, RenderRequests, RenderSystem, SkySpecular, StochasticDirect,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightGridPush {
    camera_bda: u64,
    lights_bda: u64,
    light_grid_bda: u64,
    light_count: u32,
    _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<LightGridPush>() == 32);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightingPush {
    camera_bda: u64,
    stage_output: u64,
    light_grid_bda: u64,
    environment: u64,
    filtered_shadow: u64,
    packets: u64,
    gbuf: u32,
    shadow_ao: u32,
    sky_brdf: u32,
    ltc: u32,
    outputs: u32,
    motion: u32,
    flags: u32,
    noise: u32,
    work: u64,
    tlas: u64,
    world: u64,
    guide: [u64; 2],
    cutouts: u64,
}
const _: () = assert!(std::mem::size_of::<LightingPush>() == 128);

pub struct LightGrid;
impl RenderSystem for LightGrid {
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let fb = env.frame_buffers();
        let cam_bda = fb.camera_buf.device_address;
        let light_grid_buf = rdg.track_buffer(fb.light_grid_buf.handle);
        let lg_pc = LightGridPush {
            camera_bda: cam_bda,
            lights_bda: fb.lights_buf.device_address,
            light_grid_bda: fb.light_grid_buf.device_address,
            light_count: env.gpu_scene.active_light_count,
            _pad0: 0,
        };
        rdg.add_system(
            "ClusteredLightGridCullPass",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(light_grid_buf, RdgBufferUsage::ComputeStorageWrite)],
            GpuCommand::compute(
                env.gpu_scene.pipelines.light_grid_cull,
                &lg_pc,
                engine_render_core::layout::LIGHT_GRID,
            ),
            false,
        );

        Ok(())
    }
}

#[derive(Clone, Copy)]
pub enum DirectLighting {
    Generate,
    Visibility,
    Shade,
}

/// In-place proposals between Generate and Visibility. A replacement
/// may update weights and sample IDs but must preserve exact anchors,
/// packet owners and the queue header. See light_packet.slang.
#[derive(Clone, Copy)]
pub struct LightProposals {
    pub packets: ComputeBuffer,
    pub support: Option<ComputeBuffer>,
    pub queue: ComputeBuffer,
    votes: Option<TileVotes>,
}

#[derive(Clone, Copy)]
struct TileVotes {
    raw: ComputeBuffer,
    history: PixelHistory,
}

impl LightProposals {
    /// Candidate proposals can consult previous votes, never modify them.
    pub fn previous_visibility(&self, env: &RenderContext) -> Option<ComputeBuffer> {
        self.votes?
            .history
            .previous
            .filter(|_| uses_light_guide(env.config))
    }

    fn allocate(env: &RenderContext, rdg: &mut GpuSystemGraph) -> Result<Self> {
        let t = &env.gpu_scene.targets;
        let pixels = u64::from(t.width) * u64::from(t.height);
        // Each pixel maps to one proposal or a sentinel. Even if all
        // neighbors disagree, each input can emit at most one packet.
        const _: () = assert!(engine_render_core::layout::LIGHT_INDEX_BITS <= 12);
        let packets = env.compute_buffer(rdg, "MegaLightCells", pixels * (4 + 48))?;
        let support = if env.config.options.restir.direct {
            Some(env.compute_buffer(rdg, "DiProposalSupport", pixels * 4)?)
        } else {
            None
        };
        let queue = env.compute_queue(rdg, "MegaLightWork", 16)?;
        queue.clear(rdg, "ResetMegaLightWork");
        let votes = if FilterLightVisibility.is_enabled(env) {
            let tiles = u64::from(t.width.div_ceil(8)) * u64::from(t.height.div_ceil(8));
            let bytes = 16 + tiles * 40; // guide stamp and VisibilityTile records
            let raw = env.compute_buffer(rdg, "LightVisibilityVotes", bytes)?;
            raw.clear(rdg, "ResetLightVisibility");
            let history = env.compute_history(
                rdg,
                engine_render_core::HistorySignal::Direct,
                ["LightVisibilityA", "LightVisibilityB"],
                bytes,
            )?;
            Some(TileVotes { raw, history })
        } else {
            None
        };
        Ok(Self {
            packets,
            support,
            queue,
            votes,
        })
    }

    fn bind(
        self,
        stage: DirectLighting,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        pc: &mut LightingPush,
        buffers: &mut Vec<(engine_render_core::RdgBufferId, RdgBufferUsage)>,
    ) {
        use DirectLighting::*;
        use RdgBufferUsage::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        let Self {
            packets,
            support,
            queue,
            votes,
        } = self;
        let fb = env.frame_buffers();
        buffers.push((
            packets.id,
            match stage {
                Generate => Write,
                Visibility => Both,
                Shade => Read,
            },
        ));
        pc.packets = packets.address;
        if matches!(stage, Generate)
            && let Some(mask) = support
        {
            buffers.push((mask.id, Write));
            pc.stage_output = mask.address;
        }
        if !matches!(stage, Shade) {
            buffers.push((
                queue.id,
                if matches!(stage, Generate) {
                    Both
                } else {
                    Read
                },
            ));
            pc.work = queue.address;
        }
        if let Some(TileVotes { raw, history }) = votes {
            if matches!(stage, Generate) && uses_light_guide(env.config) {
                buffers.push((rdg.track_buffer(fb.world_light_grid.handle), Read));
                if let Some(previous) = history.previous {
                    buffers.push((previous.id, Read));
                    pc.guide[0] = previous.address;
                }
            }
            if matches!(stage, Visibility) {
                buffers.push((raw.id, Both));
                pc.guide[1] = raw.address;
            }
        }
        if !matches!(stage, Shade)
            && let Some(&WorldVisibility(world)) = bb.get_custom::<WorldVisibility>()
        {
            buffers.push((
                world.id,
                if matches!(stage, Generate) {
                    Read
                } else {
                    Both
                },
            ));
            pc.world = world.address;
        }
    }
}

fn slots(low: u32, high: u32) -> u32 {
    debug_assert!(low <= 0xffff && high <= 0xffff);
    low | (high << 16)
}

impl RenderSystem for DirectLighting {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        matches!(self, Self::Shade) || env.config.options.direct.sampled()
    }
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        match self {
            Self::Generate if uses_light_guide(r.config) => r.occluder_revisions(),
            Self::Visibility if r.config.options.direct.sampled() => r.local_visibility(),
            Self::Shade if !r.config.options.direct.sampled() => r.local_visibility(),
            _ => {}
        }
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use DirectLighting::*;
        use RdgBufferUsage::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        use RdgUsage::{ComputeStorageWrite, ShaderSampledRead};
        let scene = &env.gpu_scene;
        let t = &scene.targets;
        let fb = env.frame_buffers();
        let opts = env.config.options;
        let sampled = opts.direct.sampled();
        let stride = opts.direct.sample_stride();
        let (w, h) = (t.width, t.height);
        let pixels = u64::from(w) * u64::from(h);
        let mut buffers = vec![
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(fb.lights_buf.handle), Read),
            (rdg.track_buffer(fb.feedback_buf.handle), Both),
        ];
        let mut images = vec![];
        let tlas = if matches!(self, Visibility) || (matches!(self, Shade) && !sampled) {
            scene.rays.local()
        } else {
            0
        };
        let cutouts = if tlas != 0 {
            env.shadow_reads(rdg, &mut buffers)
        } else {
            0
        };
        if cutouts == 0 {
            buffers.push((rdg.track_buffer(fb.vis_frame_buf.handle), Read));
            if !matches!(self, Visibility) {
                buffers.push((rdg.track_buffer(scene.material_table_buf.handle), Read));
            }
        }
        if !matches!(self, Visibility) {
            buffers.push((rdg.track_buffer(t.surface_buf.handle), Read));
            buffers.push((rdg.track_buffer(fb.light_grid_buf.handle), Read));
            images.extend([
                RdgImageAccess::all(bb.gbuf_albedo, ShaderSampledRead),
                RdgImageAccess::all(bb.gbuf_normal, ShaderSampledRead),
            ]);
            if matches!(self, Generate) {
                images.push(RdgImageAccess::all(bb.motion_vectors, ShaderSampledRead));
            }
        }

        let resources = if matches!(self, Generate) {
            let cells = LightProposals::allocate(env, rdg)?;
            bb.insert_custom(cells);
            Some(cells)
        } else if sampled {
            Some(
                *bb.get_custom::<LightProposals>()
                    .context("missing MegaLights proposals")?,
            )
        } else {
            None
        };

        let mut pc = LightingPush {
            camera_bda: fb.camera_buf.device_address,
            light_grid_bda: fb.light_grid_buf.device_address,
            tlas,
            cutouts,
            gbuf: bb.gbuffer_slots(rdg),
            ltc: slots(
                scene.lighting_luts.ltc_matrix,
                scene.lighting_luts.ltc_amplitude,
            ),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            noise: scene.lighting_luts.blue_noise,
            flags: u32::from(env.config.shadows_enabled())
                | (u32::from(env.config.local_shadows_enabled()) << 1)
                | (u32::from(uses_light_guide(env.config)) << 2)
                | (u32::from(stride == 1) << 3)
                | ((opts.light_samples as u32) << 4),
            ..LightingPush::zeroed()
        };
        if let Some(cells) = resources {
            cells.bind(*self, env, rdg, bb, &mut pc, &mut buffers);
        }
        let pipes = &scene.pipelines;
        let groups = [w.div_ceil(8), h.div_ceil(8), 1];
        let (label, pipeline, size) = match self {
            Generate => (
                "MegaLightsGenerate",
                pipes.mega_generate,
                DispatchSize::Groups(groups),
            ),
            Visibility => (
                "MegaLightsVisibility",
                if tlas != 0 {
                    pipes.mega_visibility_rt
                } else {
                    pipes.mega_visibility
                },
                DispatchSize::indirect(resources.context("missing visibility dispatch")?.queue.id),
            ),
            Shade => {
                images.extend([
                    RdgImageAccess::all(bb.gtao_filtered, ShaderSampledRead),
                    RdgImageAccess::all(bb.sky_prefilter, ShaderSampledRead),
                    RdgImageAccess::all(bb.raw_direct, ComputeStorageWrite),
                    RdgImageAccess::all(bb.raw_indirect, ComputeStorageWrite),
                ]);
                env.read_clouds(bb, &mut images);
                buffers.push((rdg.track_buffer(scene.sky_sh_buf.handle), Read));
                let mut shadow = 0;
                if let Some(&FilteredShadow(filtered)) = bb.get_custom::<FilteredShadow>() {
                    buffers.push((filtered.id, Read));
                    pc.filtered_shadow = filtered.address;
                } else if env.config.shadows_enabled() {
                    images.push(RdgImageAccess::all(bb.shadow_mask, ShaderSampledRead));
                    shadow = rdg.image_info(bb.shadow_mask).sampled_slot;
                }
                let sky = env.compute_buffer(rdg, "SkySpecular", pixels * 4)?;
                buffers.push((sky.id, Write));
                bb.insert_custom(SkySpecular(sky));
                pc.environment = sky.address;
                if env.lighting.diffuse_exitance {
                    let diffuse = env.compute_buffer(rdg, "DiffuseExitance", pixels * 4)?;
                    buffers.push((diffuse.id, Write));
                    bb.insert_custom(DiffuseExitance(diffuse));
                    pc.work = diffuse.address;
                }
                if env.config.filter_direct_samples() {
                    let samples = env.compute_buffer(rdg, "StochasticDirect", pixels * 12)?;
                    buffers.push((samples.id, Write));
                    pc.stage_output = samples.address;
                    bb.insert_custom(StochasticDirect {
                        samples,
                        sample_stride: stride,
                        visibility: resources.and_then(|c| c.votes).map(|v| v.history),
                    });
                }
                pc.shadow_ao = slots(shadow, rdg.image_info(bb.gtao_filtered).sampled_slot);
                pc.sky_brdf = slots(
                    rdg.image_info(bb.sky_prefilter).sampled_slot,
                    scene.lighting_luts.brdf,
                );
                pc.outputs = slots(
                    rdg.image_info(bb.raw_direct).storage_slot,
                    rdg.image_info(bb.raw_indirect).storage_slot,
                );
                (
                    if sampled {
                        "MegaLightsDirect"
                    } else {
                        "ClusteredDirect"
                    },
                    if tlas != 0 {
                        pipes.lighting_rt
                    } else {
                        pipes.lighting_direct
                    },
                    DispatchSize::Groups(groups),
                )
            }
        };
        let command = size.command(pipeline, &pc, tlas != 0);
        rdg.add_system(label, RdgQueue::Graphics, images, buffers, command, false);
        Ok(())
    }
}

/// The previous frame stores tested visibility for proposal and disocclusion
/// detection. Current raw votes cannot be dilated in place across groups.
pub struct FilterLightVisibility;
impl RenderSystem for FilterLightVisibility {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        uses_light_guide(env.config)
            || (env.config.options.direct.sampled()
                && env.config.local_shadows_enabled()
                && env.config.filter_direct_samples())
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let Some(TileVotes { raw, history }) =
            bb.get_custom::<LightProposals>().and_then(|c| c.votes)
        else {
            return Ok(());
        };
        let scene = env.gpu_scene;
        let t = &scene.targets;
        let pc = [
            env.frame_buffers().camera_buf.device_address,
            raw.address,
            history.current.address,
        ];
        rdg.add_system(
            "FilterLightVisibility",
            RdgQueue::Graphics,
            vec![],
            vec![
                (raw.id, RdgBufferUsage::ComputeStorageRead),
                (history.current.id, RdgBufferUsage::ComputeStorageWrite),
            ],
            GpuCommand::compute(
                scene.pipelines.filter_light_visibility,
                &pc,
                [t.width.div_ceil(64), t.height.div_ceil(64), 1],
            ),
            false,
        );
        rdg.mark_external_buffer_output(history.current.id);
        Ok(())
    }
}
