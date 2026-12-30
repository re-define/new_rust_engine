//! Convert engine conventions once, before HDR aliases the material buffer.
//! Providers see typed sampled textures, independent of the lighting backend.
use crate::PostPush;
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    BlackboardSlot, DiffuseSignal, GpuCommand, GpuSystemGraph, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgImageId, RdgQueue, RdgUsage as Access, RenderBlackboard,
    RenderContext, RenderRequests, RenderSystem, SpecularSignal, TaaHistorySlot, prod,
    reconstruction::{RayGuides, ReconstructionFrame, ReconstructionMode},
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GuidePush {
    camera: u64,
    visibility: u64,
    reflections: u64,
    indirect: u64,
    motion: u32,
    albedo: u32,
    normal: u32,
    brdf: u32,
    depth_out: u32,
    motion_out: u32,
    rays: [u32; 6],
}
engine_render_core::assert_push_abi!(GuidePush =>
    crate::pipelines::shaders::RECONSTRUCTION_GUIDES_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy)]
struct Inputs {
    depth: RdgImageId,
    motion: RdgImageId,
    rays: Option<[RdgImageId; 6]>,
}

impl BlackboardSlot for Inputs {
    type Product = prod::ReconstructionInputs;
    type Value = Self;
}

pub(super) fn uses_provider(env: &RenderContext) -> bool {
    env.config.options.reconstruction.mode != ReconstructionMode::Native
}

// PostPush::enable_taa is shared by the native resolve and display kernels.
// A provider uses the spatial entry only as its recorded fallback.
pub(super) const TEMPORAL: u32 = 1;
pub(super) const SPATIAL: u32 = 2;

pub(super) fn resolve_mode(env: &RenderContext) -> u32 {
    let r = &env.gpu_scene.viewport.reconstruction;
    if uses_provider(env) || r.input != r.output {
        SPATIAL
    } else if env.config.enable_taa {
        TEMPORAL
    } else {
        0
    }
}

pub(super) struct ReconstructionGuides;
impl RenderSystem for ReconstructionGuides {
    fn request_resources(&self, requests: &mut RenderRequests<'_>) {
        if requests.config.options.reconstruction.mode == ReconstructionMode::RayReconstruction {
            requests.diffuse_hit_guide();
        }
    }

    fn is_enabled(&self, env: &RenderContext) -> bool {
        uses_provider(env)
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let gpu = env.gpu_scene;
        let t = &gpu.viewport.targets;
        let (depth, motion, rays) = t
            .guides
            .as_ref()
            .context("missing guide targets")?
            .declare(rdg);
        let mut images = Vec::with_capacity(if rays.is_some() { 11 } else { 3 });
        images.extend([
            Image::all(bb.motion_vectors, Access::ShaderSampledRead),
            Image::all(depth, Access::ComputeStorageWrite),
            Image::all(motion, Access::ComputeStorageWrite),
        ]);
        let mut buffers = Vec::with_capacity(if rays.is_some() { 6 } else { 2 });
        buffers.extend([
            crate::camera_read(env, rdg),
            (
                rdg.track_buffer(t.vis64_buf.handle),
                Buffer::ComputeStorageRead,
            ),
        ]);
        let mut pc = GuidePush {
            camera: env.frame_buffers().camera_buf.device_address,
            visibility: t.vis64_buf.device_address,
            reflections: 0,
            indirect: 0,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            albedo: rdg.image_info(bb.gbuf_albedo).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            brdf: gpu.shared.lighting_luts.brdf,
            depth_out: rdg.image_info(depth).storage_slot,
            motion_out: rdg.image_info(motion).storage_slot,
            rays: [u32::MAX; 6],
        };
        if let Some(outputs) = rays {
            images.extend(
                [bb.gbuf_albedo, bb.gbuf_normal]
                    .map(|id| Image::all(id, Access::ShaderSampledRead)),
            );
            images.extend(outputs.map(|id| Image::all(id, Access::ComputeStorageWrite)));
            pc.rays = outputs.map(|id| rdg.image_info(id).storage_slot);
            buffers.push((
                rdg.track_buffer(t.surface_buf.handle),
                Buffer::ComputeStorageRead,
            ));
            buffers.push((
                rdg.track_buffer(gpu.world.material_table_buf.handle),
                Buffer::ComputeStorageRead,
            ));
            if let Some(signal) = bb.slot::<DiffuseSignal>() {
                buffers.push((signal.0.id, Buffer::ComputeStorageRead));
                pc.indirect = signal.0.address;
            }
            if let Some(signal) = bb.slot::<SpecularSignal>() {
                ensure!(
                    !signal.temporal,
                    "ray reconstruction requires unfiltered reflections"
                );
                buffers.push((signal.samples.id, Buffer::ComputeStorageRead));
                pc.reflections = signal.samples.address;
            }
        }
        let pipes = crate::pipelines::PostPipelines::get(env)?;
        rdg.add_system(
            "ReconstructionGuides",
            RdgQueue::AsyncCompute,
            images,
            buffers,
            GpuCommand::compute(
                pipes.reconstruction_guides,
                &pc,
                [t.width.div_ceil(8), t.height.div_ceil(8), 1],
            ),
            false,
        );
        bb.insert_slot::<Inputs>(Inputs {
            depth,
            motion,
            rays,
        });
        Ok(())
    }
}

pub(super) fn resolve(
    env: &RenderContext,
    rdg: &mut GpuSystemGraph,
    bb: &RenderBlackboard,
    pc: PostPush,
    fallback_pipeline: engine_rhi::PipelineHandle,
) -> Result<()> {
    let gpu = env.gpu_scene;
    let input = &env.snapshot;
    let camera = &input.camera;
    let resolve = &gpu.viewport.reconstruction;
    let taa_next = bb.require_slot::<TaaHistorySlot>()?.next;
    let Inputs {
        depth,
        motion,
        rays,
    } = *bb.require_slot::<Inputs>()?;
    let mut images = Vec::with_capacity(if rays.is_some() { 10 } else { 4 });
    images.push(Image::all(bb.hdr_color, Access::ShaderSampledRead));
    images.push(Image::all(taa_next, Access::ExternalWrite));
    images.extend([depth, motion].map(|id| Image::all(id, Access::ShaderSampledRead)));
    let groups = [pc.width.div_ceil(8), pc.height.div_ceil(8), 1];
    let guides = rays.map(|ids| {
        images.extend(ids.map(|id| Image::all(id, Access::ShaderSampledRead)));
        let [
            diffuse,
            specular,
            normal_roughness,
            hit_distance,
            diffuse_distance,
            disocclusion,
        ] = ids.map(|id| rdg.image_info(id));
        RayGuides {
            diffuse,
            specular,
            normal_roughness,
            hit_distance,
            diffuse_distance,
            disocclusion,
        }
    });
    let dt = input.time.input;
    let delta_ms = (1000. * dt.real_s().max(dt.game_s())) as f32;
    let frame = ReconstructionFrame {
        color: rdg.image_info(bb.hdr_color),
        output: rdg.image_info(taa_next),
        reverse_z: rdg.image_info(depth),
        motion: rdg.image_info(motion),
        guides,
        // glam stores column-vector matrices column-major. Identical bytes
        // describe their transposes for a row-vector, row-major consumer.
        world_to_view: camera.view_matrix().to_cols_array(),
        view_to_clip: camera.proj_matrix_unjittered().to_cols_array(),
        jitter_pixels: camera.projected_jitter_pixels(),
        delta_ms: if delta_ms > 0. {
            delta_ms.min(1000.)
        } else {
            1000. / 60.
        },
        reset: gpu.viewport.reset_reconstruction,
    };
    let (name, command) = resolve.dispatch(
        frame,
        fallback_pipeline,
        engine_rhi::PushConstants::from_pod(&pc),
        groups,
    )?;
    // The provider's fallback is a native compute dispatch using the frame camera.
    let camera_read = crate::camera_read(env, rdg);
    rdg.add_system(
        name,
        RdgQueue::Graphics,
        images,
        vec![camera_read],
        command,
        false,
    );
    Ok(())
}
