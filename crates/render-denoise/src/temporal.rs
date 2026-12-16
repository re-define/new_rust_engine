//! Separate histories keep noisy direct lighting, primary visibility and
//! reflected highlights from borrowing each other's response or lifetime.
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    DenoiseMode, FilteredShadow, GpuCommand, GpuSystemGraph, RdgBufferUsage as Buffer,
    RdgImageAccess as Image, RdgQueue, RdgUsage as Access, RenderBlackboard, RenderContext,
    RenderSystem, SpecularSignal, StochasticDirect, SurfaceMode,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Push {
    camera: u64,
    vis: u64,
    previous: u64,
    current: u64,
    source: u64,
    visibility: [u64; 2],
    motion: u32,
    normal: u32,
    image: u32,
    _pad: u32,
}
const _: () = assert!(std::mem::size_of::<Push>() == 72);

#[derive(Clone, Copy)]
pub enum Temporal {
    Shadow,
    Direct,
    Reflection,
}

impl RenderSystem for Temporal {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let c = env.config;
        c.denoiser() != DenoiseMode::Off
            && match self {
                Self::Shadow => {
                    c.shadows_enabled()
                        && env.snapshot.scene.primary_shadow_light_idx
                            < env.gpu_scene.active_light_count
                }
                Self::Direct => c.filter_direct_samples(),
                Self::Reflection => c.options.reflections != SurfaceMode::Off,
            }
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = env.gpu_scene;
        let frame = &scene.frame_bufs[env.frame_slot];
        let t = &scene.targets;
        let mut images = vec![
            Image::all(bb.motion_vectors, Access::ShaderSampledRead),
            Image::all(bb.gbuf_normal, Access::ShaderSampledRead),
        ];
        let mut buffers = vec![(
            rdg.track_buffer(t.vis64_buf.handle),
            Buffer::ComputeStorageRead,
        )];
        if !matches!(self, Self::Shadow) {
            buffers.push((
                rdg.track_buffer(frame.world_light_grid.handle),
                Buffer::ComputeStorageRead,
            ));
        }
        let mut visibility = [0; 2];
        let (pass, names, source, image) = match self {
            Self::Shadow => {
                images.push(Image::all(bb.shadow_mask, Access::ShaderSampledRead));
                (
                    "TemporalShadow",
                    ["ShadowHistoryA", "ShadowHistoryB"],
                    0,
                    rdg.image_info(bb.shadow_mask).sampled_slot,
                )
            }
            Self::Direct => {
                let Some(&StochasticDirect {
                    samples,
                    visibility: tiles,
                }) = bb.get_custom::<StochasticDirect>()
                else {
                    return Ok(());
                };
                if let Some(tiles) = tiles {
                    if !tiles.previous.fresh {
                        buffers.push((tiles.previous.id, Buffer::ComputeStorageRead));
                    }
                    buffers.push((tiles.current.id, Buffer::ComputeStorageRead));
                    visibility = [tiles.previous_address(), tiles.current.address];
                }
                buffers.push((samples.id, Buffer::ComputeStorageRead));
                images.push(Image::all(bb.raw_direct, Access::ComputeStorageReadWrite));
                (
                    "TemporalDirect",
                    ["DirectHistoryA", "DirectHistoryB"],
                    samples.address,
                    rdg.image_info(bb.raw_direct).storage_slot,
                )
            }
            Self::Reflection => {
                let Some(&SpecularSignal { samples, .. }) = bb.get_custom::<SpecularSignal>()
                else {
                    return Ok(());
                };
                buffers.push((samples.id, Buffer::ComputeStorageRead));
                (
                    "TemporalReflections",
                    ["ReflectionHistoryA", "ReflectionHistoryB"],
                    samples.address,
                    0,
                )
            }
        };
        let history = env.pixel_history(rdg, names, 16)?;
        history.declare(rdg, &mut buffers);
        let pc = Push {
            camera: frame.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            previous: history.previous_address(),
            current: history.current.address,
            source,
            visibility,
            motion: rdg.image_info(bb.motion_vectors).sampled_slot,
            normal: rdg.image_info(bb.gbuf_normal).sampled_slot,
            image,
            _pad: 0,
        };
        rdg.add_system(
            pass,
            RdgQueue::Graphics,
            images,
            buffers,
            GpuCommand::Compute {
                pipeline: scene.pipelines.temporal[*self as usize],
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [t.width.div_ceil(8), t.height.div_ceil(8), 1],
            },
            false,
        );
        match self {
            Self::Shadow => bb.insert_custom(FilteredShadow(history.current)),
            Self::Direct => (),
            Self::Reflection => bb.insert_custom(SpecularSignal {
                samples: history.current,
                temporal: true,
            }),
        }
        Ok(())
    }
}
