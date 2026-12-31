//! MegaLights owns visibility feedback, proposals and lobe reconstruction.
//! Only resolved scene-linear light and diffuse exitance leave the module.
mod filter;
pub(crate) use filter::{DirectFilter, FilterLightVisibility};
use filter::{DirectSamples, direct_history};

use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DiffuseExitance, DispatchSize, FilteredShadow, GpuSystemGraph, IndirectMode,
    PixelHistory, RdgBufferId, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
    RenderBlackboard, RenderContext, RenderRequests, RenderSystem, SkySpecular,
    pack_u16_pair as slots,
};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct LightingPush {
    camera_bda: u64,
    direct_samples: u64,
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
    exposure: u64,
    previous_colors: u64,
    visibility_hash: u64,
    cutouts: u64,
}
engine_render_core::assert_push_abi!(LightingPush =>
    crate::pipelines::shaders::MEGA_GENERATE_COMP_PUSH_BYTES,
    crate::pipelines::shaders::MEGA_VISIBILITY_COMP_PUSH_BYTES,
    crate::pipelines::shaders::MEGA_VISIBILITY_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::MEGA_VISIBILITY_FIXED_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::MEGA_VISIBILITY_NO_VM_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::MEGA_VISIBILITY_SCREEN_RT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::LIGHTING_GLOBAL_COMP_PUSH_BYTES,
    crate::pipelines::shaders::LIGHTING_MEGA_COMP_PUSH_BYTES,
    crate::pipelines::shaders::LIGHTING_DIRECT_COMP_PUSH_BYTES,
    crate::pipelines::shaders::LIGHTING_RT_COMP_PUSH_BYTES,
);

/// True when any uploaded primary light is a local emitter (anything other than Directional/SkyAmbient).
#[inline]
pub(crate) fn has_local_lights(env: &RenderContext) -> bool {
    let n = env.gpu_scene.world.active_light_count as usize;
    env.snapshot
        .scene
        .lights
        .iter()
        .take(n)
        .any(|l| !matches!((l.dir_and_type[3] + 0.5) as u32, 0 | 6))
}

#[derive(Clone, Copy)]
pub enum DirectLighting {
    Generate,
    Visibility,
    Shade,
}

/// A single entry owns every selected light for one receiver. Visibility
/// updates the weights in place and publishes all votes in the same pass.
#[derive(Clone, Copy)]
struct LightProposals {
    has_local: bool,
    packets: ComputeBuffer,
    queue: ComputeBuffer,
    votes: ComputeBuffer,
    hashes: PixelHistory,
    colors: Option<PixelHistory>,
}

impl engine_render_core::BlackboardSlot for LightProposals {
    type Product = engine_render_core::prod::LightProposals;
    type Value = Self;
}

struct ProposalLayout {
    cells: u64,
    queue_bytes: u64,
    votes: u64,
    history_bytes: u64,
}

impl ProposalLayout {
    fn new(
        w: u32,
        h: u32,
        opts: &engine_render_core::RenderOptions,
        has_local: bool,
    ) -> Result<Self> {
        let stride = opts.direct.sample_stride();
        let cells = u64::from(w.div_ceil(stride)) * u64::from(h.div_ceil(stride));
        // cs_generate packs (index << 2) | slot. reserveJobs64 rounds
        // the job count up by 63 in uint arithmetic before division.
        anyhow::ensure!(
            (1..=1 << 30).contains(&cells),
            "MegaLights cell count {cells} for {w}x{h} exceeds the packet index range"
        );
        let ray_slots = if has_local {
            cells * opts.light_samples as u64
        } else {
            0
        };
        anyhow::ensure!(
            ray_slots <= u64::from(u32::MAX - 63),
            "MegaLights job count {ray_slots} for {w}x{h} exceeds the indirect counter range"
        );
        let tiles = u64::from(w.div_ceil(8)) * u64::from(h.div_ceil(8));
        // With no local lights cs_generate returns, cs_visibility has
        // zero indirect groups and FilterLightVisibility clears the stamp.
        // Keep complete sentinel records and the full ping-pong history.
        Ok(Self {
            cells: if has_local { cells } else { 1 },
            queue_bytes: 16 + ray_slots * 4,
            votes: if has_local { tiles } else { 1 },
            history_bytes: 16 + tiles * lighting_stride::VISIBILITY_TILE,
        })
    }
}

impl LightProposals {
    fn allocate(env: &RenderContext, rdg: &mut GpuSystemGraph, has_local: bool) -> Result<Self> {
        let t = &env.gpu_scene.viewport.targets;
        let stride = env.config.options.direct.sample_stride();
        let layout = ProposalLayout::new(t.width, t.height, &env.config.options, has_local)?;
        const _: () = assert!(engine_render_core::layout::LIGHT_INDEX_BITS <= 12);
        // The pool retains a fixed size per name. Switching sampling rate
        // in a live view must never alias an in-flight half-rate allocation.
        let (packet_key, queue_key) = if stride == 1 {
            (
                engine_render_core::buf::MEGA_LIGHT_CELLS_FULL,
                engine_render_core::buf::MEGA_LIGHT_WORK_FULL,
            )
        } else {
            (
                engine_render_core::buf::MEGA_LIGHT_CELLS,
                engine_render_core::buf::MEGA_LIGHT_WORK,
            )
        };
        let packets = env.transient_buffer_typed(rdg, packet_key, layout.cells)?;
        let queue = env.transient_queue_bytes(rdg, queue_key, layout.queue_bytes)?;
        rdg.fill_buffer_range(
            "ResetMegaLightWork",
            RdgQueue::AsyncCompute,
            queue.id,
            0,
            16,
            0,
        );
        let votes = env.transient_buffer_typed(
            rdg,
            engine_render_core::buf::LIGHT_VISIBILITY_VOTES,
            layout.votes,
        )?;
        if has_local {
            rdg.fill_buffer_on_queue("ResetLightVisibility", RdgQueue::AsyncCompute, votes.id, 0);
        } else {
            rdg.fill_buffer_range(
                "ResetLightVisibility",
                RdgQueue::AsyncCompute,
                votes.id,
                0,
                16,
                0,
            );
        }
        let hashes = env.compute_history_bytes(
            rdg,
            engine_render_core::HistorySignal::Direct,
            engine_render_core::buf::LIGHT_VISIBILITY_HISTORY,
            layout.history_bytes,
        )?;
        let colors = direct_history(env, rdg)?;
        Ok(Self {
            has_local,
            packets,
            queue,
            votes,
            hashes,
            colors,
        })
    }

    fn bind(
        self,
        stage: DirectLighting,
        pc: &mut LightingPush,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        use DirectLighting::*;
        use RdgBufferUsage::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        pc.packets = self.packets.address;
        pc.work = self.queue.address;
        match stage {
            Generate => {
                buffers.extend([
                    (self.packets.id, Write),
                    (self.queue.id, Both),
                    (self.votes.id, Both),
                ]);
                // Reuse unused `direct_samples` push slot to publish non-shadowing votes in `cs_generate`.
                pc.direct_samples = self.votes.address;
                if let Some(previous) = self.hashes.previous {
                    buffers.push((previous.id, Read));
                    pc.visibility_hash = previous.address;
                }
                if let Some(previous) = self.colors.and_then(|h| h.previous) {
                    buffers.push((previous.id, Read));
                    pc.previous_colors = previous.address;
                }
            }
            Visibility => {
                buffers.extend([
                    (self.packets.id, Both),
                    (self.queue.id, Read),
                    (self.votes.id, Both),
                ]);
                pc.visibility_hash = self.votes.address;
            }
            Shade => {
                buffers.push((self.packets.id, Read));
                pc.work = 0;
                if let Some(previous) = self.colors.and_then(|h| h.previous) {
                    buffers.push((previous.id, Read));
                    pc.previous_colors = previous.address;
                }
            }
        }
    }
}

struct StageIo {
    images: Vec<RdgImageAccess>,
    buffers: Vec<(RdgBufferId, RdgBufferUsage)>,
    cutouts: u64,
    light_grid_bda: u64,
}

struct StagePass<'a> {
    pipes: &'a crate::pipelines::DirectPipelines,
    resources: Option<LightProposals>,
    has_local: bool,
    pc: LightingPush,
    images: Vec<RdgImageAccess>,
    buffers: Vec<(RdgBufferId, RdgBufferUsage)>,
}

impl StagePass<'_> {
    fn bind_shade(
        &mut self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<(&'static str, engine_rhi::PipelineHandle, DispatchSize)> {
        use RdgBufferUsage::{ComputeStorageRead as Read, ComputeStorageWrite as Write};
        use RdgUsage::{ComputeStorageWrite, ShaderSampledRead};
        let scene = &env.gpu_scene;
        let t = &scene.viewport.targets;
        let fb = env.frame_buffers();
        let opts = env.config.options;
        let sampled = opts.direct.sampled();
        let stride = opts.direct.sample_stride();
        let (w, h) = (t.width, t.height);
        let pixels = u64::from(w) * u64::from(h);
        let sky_res = engine_render_core::SkyState::bind_frame(scene, rdg, bb)?;
        let gtao_filtered = bb.require_slot::<engine_render_core::GtaoSlot>()?.filtered;
        self.images.extend([
            RdgImageAccess::all(gtao_filtered, ShaderSampledRead),
            RdgImageAccess::all(sky_res.prefilter, ShaderSampledRead),
            RdgImageAccess::all(bb.raw_direct, ComputeStorageWrite),
            RdgImageAccess::all(bb.raw_indirect, ComputeStorageWrite),
        ]);
        env.read_clouds(bb, &mut self.images);
        self.buffers
            .push((rdg.track_buffer(fb.atmosphere_buf.handle), Read));
        self.buffers.push((sky_res.sky_sh_id, Read));
        let mut shadow = 0;
        if let Some(&FilteredShadow(filtered)) = bb.slot::<FilteredShadow>() {
            self.buffers.push((filtered.id, Read));
            self.pc.filtered_shadow = filtered.address;
        } else if env.config.shadows_enabled() {
            self.images
                .push(RdgImageAccess::all(bb.shadow_mask, ShaderSampledRead));
            shadow = rdg.image_info(bb.shadow_mask).sampled_slot;
        }
        let sky = env.transient_buffer_typed(rdg, engine_render_core::buf::SKY_SPECULAR, pixels)?;
        self.buffers.push((sky.id, Write));
        bb.insert_slot::<SkySpecular>(SkySpecular(sky));
        self.pc.environment = sky.address;
        if env.has_demand::<engine_render_core::demand::DiffuseExitanceDemand>() {
            let diffuse =
                env.transient_buffer_typed(rdg, engine_render_core::buf::DIFFUSE_EXITANCE, pixels)?;
            self.buffers.push((diffuse.id, Write));
            bb.insert_slot::<DiffuseExitance>(DiffuseExitance(diffuse));
            self.pc.work = diffuse.address;
        }
        let history = match self.resources {
            Some(cells) => cells.colors,
            None => direct_history(env, rdg)?,
        };
        if let Some(history) = history {
            let samples = if self.has_local {
                let buf = env.transient_buffer_typed(
                    rdg,
                    engine_render_core::buf::STOCHASTIC_DIRECT,
                    pixels,
                )?;
                self.buffers.push((buf.id, Write));
                self.pc.direct_samples = buf.address;
                Some(buf)
            } else {
                self.pc.direct_samples = 0;
                None
            };
            bb.insert_slot::<DirectSamples>(DirectSamples {
                samples,
                history,
                stride,
            });
        }
        self.pc.shadow_ao = slots(shadow, rdg.image_info(gtao_filtered).sampled_slot);
        self.pc.sky_brdf = slots(
            rdg.image_info(sky_res.prefilter).sampled_slot,
            scene.shared.lighting_luts.brdf,
        );
        self.pc.outputs = slots(
            rdg.image_info(bb.raw_direct).storage_slot,
            rdg.image_info(bb.raw_indirect).storage_slot,
        );
        let pipeline = if !self.has_local {
            self.pipes.lighting_global
        } else if sampled {
            debug_assert!(self.pc.packets != 0 && self.pc.tlas == 0);
            // On the screen-only GI path the shared kernel overlaps probe
            // projection better. Both kernels consume the same light packets.
            if opts.indirect == IndirectMode::Gi12 && scene.world.rays.surface() == 0 {
                self.pipes.lighting_direct
            } else {
                self.pipes.lighting_mega
            }
        } else if self.pc.tlas != 0 {
            self.pipes.lighting_rt
        } else {
            self.pipes.lighting_direct
        };
        Ok((
            if sampled {
                "MegaLightsDirect"
            } else {
                "ClusteredDirect"
            },
            pipeline,
            DispatchSize::Groups([w.div_ceil(8), h.div_ceil(8), 1]),
        ))
    }
}

impl DirectLighting {
    fn prepare_io(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        tlas: u64,
        screen_first: bool,
    ) -> Result<StageIo> {
        use DirectLighting::*;
        use RdgBufferUsage::ComputeStorageRead as Read;
        use RdgUsage::ShaderSampledRead;
        let scene = &env.gpu_scene;
        let t = &scene.viewport.targets;
        let fb = env.frame_buffers();
        let sampled = env.config.options.direct.sampled();
        let mut images = Vec::new();
        let mut buffers = vec![
            (rdg.track_buffer(fb.camera_buf.handle), Read),
            (rdg.track_buffer(t.vis64_buf.handle), Read),
            (rdg.track_buffer(fb.lights_buf.handle), Read),
            (
                rdg.track_buffer(fb.feedback_buf.handle),
                RdgBufferUsage::ComputeAtomicOverlap,
            ),
        ];
        let cutouts = if tlas != 0 {
            env.shadow_reads(rdg, &mut buffers)
        } else {
            0
        };
        if screen_first {
            buffers.extend([
                (rdg.track_buffer(t.hiz_pyramid_buf.handle), Read),
                (rdg.track_buffer(t.shading_mask_buf.handle), Read),
            ]);
        }
        if cutouts == 0 {
            buffers.push((rdg.track_buffer(fb.vis_frame_buf.handle), Read));
            if !matches!(self, Visibility) {
                buffers.push((
                    rdg.track_buffer(scene.world.material_table_buf.handle),
                    Read,
                ));
            }
        }
        let mut light_grid_bda = 0;
        if !matches!(self, Visibility) {
            buffers.push((rdg.track_buffer(t.surface_buf.handle), Read));
            light_grid_bda = bb.read_light_grid(&mut buffers)?;
            images.extend([
                RdgImageAccess::all(bb.gbuf_albedo, ShaderSampledRead),
                RdgImageAccess::all(bb.gbuf_normal, ShaderSampledRead),
            ]);
            if matches!(self, Generate) || (matches!(self, Shade) && sampled) {
                images.push(RdgImageAccess::all(bb.motion_vectors, ShaderSampledRead));
            }
        }
        Ok(StageIo {
            images,
            buffers,
            cutouts,
            light_grid_bda,
        })
    }
}

impl RenderSystem for DirectLighting {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        matches!(self, Self::Shade) || env.config.options.direct.sampled()
    }
    fn request_resources(&self, r: &mut RenderRequests<'_>) {
        let sampled = r.config.options.direct.sampled();
        match self {
            Self::Generate if sampled => {
                r.camera_light_grid();
            }
            Self::Visibility if sampled => r.local_visibility(),
            Self::Shade => {
                r.camera_light_grid();
                if !sampled {
                    r.local_visibility();
                }
            }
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
        use RdgBufferUsage::ComputeStorageRead as Read;
        let scene = &env.gpu_scene;
        let t = &scene.viewport.targets;
        let fb = env.frame_buffers();
        let opts = env.config.options;
        let sampled = opts.direct.sampled();
        let stride = opts.direct.sample_stride();
        let (w, h) = (t.width, t.height);
        let existing = if sampled && !matches!(self, Generate) {
            Some(*bb.require_slot::<LightProposals>()?)
        } else {
            None
        };
        let has_local = existing.map_or_else(|| has_local_lights(env), |cells| cells.has_local);
        let tlas = if matches!(self, Visibility) || (matches!(self, Shade) && !sampled && has_local)
        {
            scene.world.rays.local()
        } else {
            0
        };
        let screen_first = matches!(self, Visibility) && tlas != 0 && opts.rays.screen_first(true);
        let mut io = self.prepare_io(env, rdg, bb, tlas, screen_first)?;
        let resources = if matches!(self, Generate) {
            let cells = LightProposals::allocate(env, rdg, has_local)?;
            bb.insert_slot::<LightProposals>(cells);
            Some(cells)
        } else {
            existing
        };

        let mut pc = LightingPush {
            camera_bda: fb.camera_buf.device_address,
            light_grid_bda: io.light_grid_bda,
            tlas,
            cutouts: io.cutouts,
            gbuf: bb.gbuffer_slots(rdg),
            ltc: slots(
                scene.shared.lighting_luts.ltc_matrix,
                scene.shared.lighting_luts.ltc_amplitude,
            ),
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            noise: scene.shared.lighting_luts.blue_noise,
            flags: u32::from(env.config.shadows_enabled())
                | (u32::from(env.config.local_shadows_enabled()) << 1)
                | (u32::from(screen_first) << 2)
                | (u32::from(stride == 1) << 3)
                | ((opts.light_samples as u32) << 4)
                | (u32::from(has_local) << 7),
            ..LightingPush::zeroed()
        };
        if let Some(cells) = resources {
            cells.bind(*self, &mut pc, &mut io.buffers);
        }
        if pc.previous_colors != 0 {
            io.buffers
                .push((rdg.track_buffer(fb.world_light_grid.handle), Read));
        }
        if !matches!(self, Visibility) {
            pc.exposure = env.read_exposure(rdg, &mut io.buffers)?;
        }
        let pipes = crate::pipelines::DirectPipelines::get(env)?;
        let mut pass = StagePass {
            pipes: &pipes,
            resources,
            has_local,
            pc,
            images: io.images,
            buffers: io.buffers,
        };
        let (label, pipeline, size) = match self {
            Generate => {
                let groups = if has_local {
                    [w.div_ceil(8 * stride), h.div_ceil(8 * stride), 1]
                } else {
                    [1, 1, 1]
                };
                (
                    "MegaLightsGenerate",
                    pipes.mega_generate,
                    DispatchSize::Groups(groups),
                )
            }
            Visibility => {
                let pipe = if tlas == 0 {
                    pipes.mega_visibility
                } else if screen_first {
                    pipes.mega_visibility_screen_rt
                } else {
                    scene.world.rays.select_traversal_pipeline(
                        pipes.mega_visibility_fixed_rt,
                        pipes.mega_visibility_no_vm_rt,
                        pipes.mega_visibility_rt,
                    )
                };
                (
                    "MegaLightsVisibility",
                    pipe,
                    DispatchSize::indirect(
                        pass.resources
                            .context("missing visibility dispatch")?
                            .queue
                            .id,
                    ),
                )
            }
            Shade => pass.bind_shade(env, rdg, bb)?,
        };
        let command = size.command(pipeline, &pass.pc, tlas != 0);
        let queue = if matches!(self, Generate | Visibility) {
            RdgQueue::AsyncCompute
        } else {
            RdgQueue::Graphics
        };
        rdg.add_system(label, queue, pass.images, pass.buffers, command, false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_render_core::{DirectMode, LightSamples, RenderOptions};

    #[test]
    fn inactive_proposals_keep_history_extent_and_only_reset_storage() -> Result<()> {
        for direct in [DirectMode::Mega, DirectMode::MegaFull] {
            for light_samples in [LightSamples::One, LightSamples::Two, LightSamples::Four] {
                let opts = RenderOptions {
                    direct,
                    light_samples,
                    ..Default::default()
                };
                let active = ProposalLayout::new(1921, 1081, &opts, true)?;
                let inactive = ProposalLayout::new(1921, 1081, &opts, false)?;
                let cells = if direct == DirectMode::Mega {
                    961 * 541
                } else {
                    1921 * 1081
                };
                assert_eq!(active.cells, cells);
                assert_eq!(active.queue_bytes, 16 + cells * light_samples as u64 * 4);
                assert_eq!(active.votes, 241 * 136);
                assert_eq!(
                    active.history_bytes,
                    16 + active.votes * lighting_stride::VISIBILITY_TILE
                );
                assert_eq!(inactive.history_bytes, active.history_bytes);
                assert_eq!(
                    (inactive.cells, inactive.queue_bytes, inactive.votes),
                    (1, 16, 1)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn proposals_check_packed_indices_and_indirect_rounding_before_allocation() {
        let mut opts = RenderOptions {
            direct: DirectMode::MegaFull,
            light_samples: LightSamples::One,
            ..Default::default()
        };
        assert!(ProposalLayout::new(32768, 32768, &opts, true).is_ok());
        assert!(ProposalLayout::new(32768, 32769, &opts, true).is_err());
        opts.light_samples = LightSamples::Four;
        assert!(ProposalLayout::new(32768, 32768, &opts, true).is_err());
        assert!(ProposalLayout::new(u32::MAX, u32::MAX, &opts, true).is_err());
    }
}
