//! Direct visibility, probe bounces and cache rays share a GPU queue header.
//! See dispatch_queue.slang. RDG infers indirect access from the command.
use engine_render_core::{ComputeBuffer, GpuCommand, layout::draw_flags::DISPATCH_ROW_GROUPS};
use engine_rhi_vulkan::vk;

pub(crate) fn indirect(
    work: ComputeBuffer,
    pipeline: vk::Pipeline,
    push_constants: Vec<u8>,
    reads_tlas: bool,
) -> GpuCommand {
    let args_buffer = work.id;
    if reads_tlas {
        GpuCommand::RayQueryIndirect {
            pipeline,
            push_constants,
            args_buffer,
            args_offset: 0,
        }
    } else {
        GpuCommand::ComputeIndirect {
            pipeline,
            push_constants,
            args_buffer,
            args_offset: 0,
        }
    }
}

pub(crate) fn dispatch_groups(groups: u32) -> [u32; 3] {
    [
        groups.min(DISPATCH_ROW_GROUPS),
        groups.div_ceil(DISPATCH_ROW_GROUPS).max(1),
        1,
    ]
}
pub(crate) fn dispatch_64(count: u32) -> [u32; 3] {
    dispatch_groups(count.div_ceil(64))
}

#[cfg(test)]
mod tests {
    use super::{DISPATCH_ROW_GROUPS, dispatch_64};

    #[test]
    fn dispatch_64_spills_at_the_vulkan_row_limit() {
        let row = DISPATCH_ROW_GROUPS;
        assert_eq!(dispatch_64(0), [0, 1, 1]);
        assert_eq!(dispatch_64(65), [2, 1, 1]);
        assert_eq!(dispatch_64(row * 64), [row, 1, 1]);
        assert_eq!(dispatch_64(row * 64 + 1), [row, 2, 1]);
        assert_eq!(dispatch_64(row * 128), [row, 2, 1]);
    }
}
