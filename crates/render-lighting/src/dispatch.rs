//! Map a linear work list to two-dimensional dispatches (`shaders/sampling/dispatch_queue.slang`).
use engine_render_core::layout::draw_flags::DISPATCH_ROW_GROUPS;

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
