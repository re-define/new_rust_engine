//! MegaLights owns visibility feedback, proposals and lobe reconstruction.
//! Only resolved scene-linear light and diffuse exitance leave the module.
mod filter;
pub(crate) use filter::DirectFilter;
use filter::{DirectSamples, direct_history};

use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use engine_render_core::layout::lighting_stride;
use engine_render_core::{
    ComputeBuffer, DiffuseExitance, DispatchSize, FilteredShadow, GpuCommand, GpuSystemGraph,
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

impl LightProposals {
    fn allocate(env: &RenderContext, rdg: &mut GpuSystemGraph) -> Result<Self> {
        let t = &env.gpu_scene.viewport.targets;
        let stride = env.config.options.direct.sample_stride();
        let cells = u64::from(t.width.div_ceil(stride)) * u64::from(t.height.div_ceil(stride));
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
        let packets = env.transient_buffer_typed(rdg, packet_key, cells)?;
        let ray_slots = cells * (env.config.options.light_samples as u64).max(1);
        let queue = env.transient_queue_bytes(rdg, queue_key, 16 + ray_slots * 4)?;
        rdg.fill_buffer_range(
            "ResetMegaLightWork",
            RdgQueue::AsyncCompute,
            queue.id,
            0,
            16,
            0,
        );
        let tiles = u64::from(t.width.div_ceil(8)) * u64::from(t.height.div_ceil(8));
        let bytes = tiles * lighting_stride::VISIBILITY_TILE;
        let votes = env.transient_buffer_typed(
            rdg,
            engine_render_core::buf::LIGHT_VISIBILITY_VOTES,
            tiles,
        )?;
        if has_local_lights(env) {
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
            16 + bytes,
        )?;
        let colors = direct_history(env, rdg)?;
        Ok(Self {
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

struct PassAccesses {
    images: Vec<RdgImageAccess>,
    buffers: Vec<(RdgBufferId, RdgBufferUsage)>,
}

fn bind_shade(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &mut RenderBlackboard,
    resources: Option<LightProposals>,
    pc: &mut LightingPush,
    io: &mut PassAccesses,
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
    io.images.extend([
        RdgImageAccess::all(gtao_filtered, ShaderSampledRead),
        RdgImageAccess::all(sky_res.prefilter, ShaderSampledRead),
        RdgImageAccess::all(bb.raw_direct, ComputeStorageWrite),
        RdgImageAccess::all(bb.raw_indirect, ComputeStorageWrite),
    ]);
    env.read_clouds(bb, &mut io.images);
    io.buffers
        .push((rdg.track_buffer(fb.atmosphere_buf.handle), Read));
    io.buffers.push((sky_res.sky_sh_id, Read));
    let mut shadow = 0;
    if let Some(&FilteredShadow(filtered)) = bb.slot::<FilteredShadow>() {
        io.buffers.push((filtered.id, Read));
        pc.filtered_shadow = filtered.address;
    } else if env.config.shadows_enabled() {
        io.images
            .push(RdgImageAccess::all(bb.shadow_mask, ShaderSampledRead));
        shadow = rdg.image_info(bb.shadow_mask).sampled_slot;
    }
    let sky = env.transient_buffer_typed(rdg, engine_render_core::buf::SKY_SPECULAR, pixels)?;
    io.buffers.push((sky.id, Write));
    bb.insert_slot::<SkySpecular>(SkySpecular(sky));
    pc.environment = sky.address;
    if env.has_demand::<engine_render_core::demand::DiffuseExitanceDemand>() {
        let diffuse =
            env.transient_buffer_typed(rdg, engine_render_core::buf::DIFFUSE_EXITANCE, pixels)?;
        io.buffers.push((diffuse.id, Write));
        bb.insert_slot::<DiffuseExitance>(DiffuseExitance(diffuse));
        pc.work = diffuse.address;
    }
    let history = match resources {
        Some(cells) => cells.colors,
        None => direct_history(env, rdg)?,
    };
    if let Some(history) = history {
        let has_local = has_local_lights(env);
        let samples = if has_local {
            let buf = env.transient_buffer_typed(
                rdg,
                engine_render_core::buf::STOCHASTIC_DIRECT,
                pixels,
            )?;
            io.buffers.push((buf.id, Write));
            pc.direct_samples = buf.address;
            Some(buf)
        } else {
            pc.direct_samples = 0;
            None
        };
        bb.insert_slot::<DirectSamples>(DirectSamples {
            samples,
            history,
            stride,
            has_local,
        });
    }
    pc.shadow_ao = slots(shadow, rdg.image_info(gtao_filtered).sampled_slot);
    pc.sky_brdf = slots(
        rdg.image_info(sky_res.prefilter).sampled_slot,
        scene.shared.lighting_luts.brdf,
    );
    pc.outputs = slots(
        rdg.image_info(bb.raw_direct).storage_slot,
        rdg.image_info(bb.raw_indirect).storage_slot,
    );
    let pipes = crate::pipelines::DirectPipelines::get(env)?;
    Ok((
        if sampled {
            "MegaLightsDirect"
        } else {
            "ClusteredDirect"
        },
        if pc.tlas != 0 {
            pipes.lighting_rt
        } else {
            pipes.lighting_direct
        },
        DispatchSize::Groups([w.div_ceil(8), h.div_ceil(8), 1]),
    ))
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
        use RdgUsage::ShaderSampledRead;
        let scene = &env.gpu_scene;
        let t = &scene.viewport.targets;
        let fb = env.frame_buffers();
        let opts = env.config.options;
        let sampled = opts.direct.sampled();
        let stride = opts.direct.sample_stride();
        let (w, h) = (t.width, t.height);
        let mut io = PassAccesses {
            images: Vec::new(),
            buffers: vec![
                (rdg.track_buffer(fb.camera_buf.handle), Read),
                (rdg.track_buffer(t.vis64_buf.handle), Read),
                (rdg.track_buffer(fb.lights_buf.handle), Read),
                (
                    rdg.track_buffer(fb.feedback_buf.handle),
                    RdgBufferUsage::ComputeAtomicOverlap,
                ),
            ],
        };
        let tlas = if matches!(self, Visibility) || (matches!(self, Shade) && !sampled) {
            scene.world.rays.local()
        } else {
            0
        };
        let cutouts = if tlas != 0 {
            env.shadow_reads(rdg, &mut io.buffers)
        } else {
            0
        };
        let screen_first = matches!(self, Visibility) && tlas != 0 && opts.rays.screen_first(true);
        if screen_first {
            io.buffers.extend([
                (rdg.track_buffer(t.hiz_pyramid_buf.handle), Read),
                (rdg.track_buffer(t.shading_mask_buf.handle), Read),
            ]);
        }
        if cutouts == 0 {
            io.buffers
                .push((rdg.track_buffer(fb.vis_frame_buf.handle), Read));
            if !matches!(self, Visibility) {
                io.buffers.push((
                    rdg.track_buffer(scene.world.material_table_buf.handle),
                    Read,
                ));
            }
        }
        let mut light_grid_bda = 0;
        if !matches!(self, Visibility) {
            io.buffers
                .push((rdg.track_buffer(t.surface_buf.handle), Read));
            light_grid_bda = bb.read_light_grid(&mut io.buffers)?;
            io.images.extend([
                RdgImageAccess::all(bb.gbuf_albedo, ShaderSampledRead),
                RdgImageAccess::all(bb.gbuf_normal, ShaderSampledRead),
            ]);
            if matches!(self, Generate) || (matches!(self, Shade) && sampled) {
                io.images
                    .push(RdgImageAccess::all(bb.motion_vectors, ShaderSampledRead));
            }
        }

        let resources = if matches!(self, Generate) {
            let cells = LightProposals::allocate(env, rdg)?;
            bb.insert_slot::<LightProposals>(cells);
            Some(cells)
        } else if sampled {
            Some(*bb.require_slot::<LightProposals>()?)
        } else {
            None
        };

        let has_local = has_local_lights(env);
        let mut pc = LightingPush {
            camera_bda: fb.camera_buf.device_address,
            light_grid_bda,
            tlas,
            cutouts,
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
        let (label, pipeline, size) = match self {
            Generate => {
                let pipes = crate::pipelines::DirectPipelines::get(env)?;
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
                let pipes = crate::pipelines::DirectPipelines::get(env)?;
                let pipe = if tlas == 0 {
                    pipes.mega_visibility
                } else if screen_first {
                    pipes.mega_visibility_screen_rt
                } else if scene.world.rays.opaque_geometry() {
                    pipes.mega_visibility_fixed_rt
                } else if !scene.world.rays.has_interpreted_cutout() {
                    pipes.mega_visibility_no_vm_rt
                } else {
                    pipes.mega_visibility_rt
                };
                (
                    "MegaLightsVisibility",
                    pipe,
                    DispatchSize::indirect(
                        resources.context("missing visibility dispatch")?.queue.id,
                    ),
                )
            }
            Shade => bind_shade(env, rdg, bb, resources, &mut pc, &mut io)?,
        };
        let command = size.command(pipeline, &pc, tlas != 0);
        let queue = if matches!(self, Generate | Visibility) {
            RdgQueue::AsyncCompute
        } else {
            RdgQueue::Graphics
        };
        rdg.add_system(label, queue, io.images, io.buffers, command, false);
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FilterLightVisibilityPush {
    camera: u64,
    votes: u64,
    history: u64,
}
engine_render_core::assert_push_abi!(FilterLightVisibilityPush =>
    crate::pipelines::shaders::FILTER_LIGHT_VISIBILITY_COMP_PUSH_BYTES,
);

/// Publish the cross-tile union for the next frame. No shading stage
/// reads this frame's hash or treats a previous shadow as a ray result.
pub(crate) struct FilterLightVisibility;
impl RenderSystem for FilterLightVisibility {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.options.direct.sampled()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let LightProposals {
            votes: raw,
            hashes: history,
            ..
        } = *bb.require_slot::<LightProposals>()?;
        let t = &env.gpu_scene.viewport.targets;
        let fb = env.frame_buffers();
        let camera = rdg.track_buffer(fb.camera_buf.handle);
        let has_local = has_local_lights(env);
        let pc = FilterLightVisibilityPush {
            camera: fb.camera_buf.device_address,
            votes: if has_local { raw.address } else { 0 },
            history: history.current.address,
        };
        let pipes = crate::pipelines::DirectPipelines::get(env)?;
        let groups = if has_local {
            [t.width.div_ceil(64), t.height.div_ceil(64), 1]
        } else {
            [1, 1, 1]
        };
        rdg.add_system(
            "FilterLightVisibility",
            RdgQueue::AsyncCompute,
            vec![],
            vec![
                (camera, RdgBufferUsage::ComputeStorageRead),
                (raw.id, RdgBufferUsage::ComputeStorageRead),
                (history.current.id, RdgBufferUsage::ComputeStorageWrite),
            ],
            GpuCommand::compute(pipes.filter_light_visibility, &pc, groups),
            false,
        );
        rdg.mark_external_buffer_output(history.current.id);
        Ok(())
    }
}
