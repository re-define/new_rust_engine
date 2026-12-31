use super::*;
use engine_rhi::{CommandBufferHandle, DynamicRenderingPassDesc, PipelineHandle};
use engine_rhi::{Extent3D, Format, ImageAspect, ImageHandle, ImageLayout, Rect2D};

pub(super) fn dummy_img(handle: u64, mips: u32) -> RenderImageResource {
    RenderImageResource {
        image: ImageHandle::from_raw(handle),
        view: engine_rhi::ImageViewHandle::null(),
        format: Format::R16G16B16A16Sfloat,
        aspect: ImageAspect::COLOR,
        extent: Extent3D {
            width: 64,
            height: 64,
            depth: 1,
        },
        mip_levels: mips,
        array_layers: 1,
        sampled_slot: 0,
        storage_slot: 0,
    }
}

pub(super) fn dummy_array_img(handle: u64, mips: u32, layers: u32) -> RenderImageResource {
    RenderImageResource {
        array_layers: layers,
        ..dummy_img(handle, mips)
    }
}

pub(super) fn dispatch() -> GpuCommand {
    GpuCommand::compute(PipelineHandle::null(), &(), [1; 3])
}

mod alias_handoffs;
mod async_queues;
mod barriers;
mod culling;
mod render_pass_merge;
mod transient;
