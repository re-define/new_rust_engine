//! Byte coverage of the tightly packed, one-layer copies recorded by the RHI.
use super::*;
use crate::convert::vk_format;
use anyhow::Context;
use engine_rhi::{Extent3D, Format};

#[derive(Clone, Copy, Serialize)]
pub(super) struct ImageInfo {
    format: i32,
    extent: [u32; 3],
    pub(super) mips: u32,
}

impl ImageInfo {
    pub fn new(format: Format, extent: Extent3D, mips: u32) -> Self {
        Self {
            format: vk_format(format).as_raw(),
            extent: [extent.width, extent.height, extent.depth],
            mips,
        }
    }

    pub fn bytes(self, mip: u32, offset: [i32; 3], extent: Extent3D) -> Result<u64> {
        ensure!(
            mip < self.mips && mip < 32,
            "invalid mip {mip} of {}",
            self.mips
        );
        let (block, bytes) = match vk::Format::from_raw(self.format) {
            vk::Format::BC5_UNORM_BLOCK
            | vk::Format::BC7_UNORM_BLOCK
            | vk::Format::BC7_SRGB_BLOCK => ([4, 4, 1], 16_u64),
            vk::Format::R8_UNORM => ([1; 3], 1),
            vk::Format::R8G8_UNORM | vk::Format::R16_SFLOAT => ([1; 3], 2),
            vk::Format::R8G8B8A8_UNORM
            | vk::Format::R8G8B8A8_SRGB
            | vk::Format::B8G8R8A8_UNORM
            | vk::Format::B8G8R8A8_SRGB
            | vk::Format::A2B10G10R10_UNORM_PACK32
            | vk::Format::B10G11R11_UFLOAT_PACK32
            | vk::Format::R16G16_SFLOAT
            | vk::Format::R32_UINT
            | vk::Format::R32_SFLOAT => ([1; 3], 4),
            vk::Format::R32G32_UINT
            | vk::Format::R32G32_SFLOAT
            | vk::Format::R16G16B16A16_SFLOAT => ([1; 3], 8),
            vk::Format::R32G32B32A32_SFLOAT => ([1; 3], 16),
            _ => anyhow::bail!("unknown copy footprint for Vulkan format {}", self.format),
        };
        let mut size = bytes;
        for (axis, len) in [extent.width, extent.height, extent.depth]
            .into_iter()
            .enumerate()
        {
            let start = u32::try_from(offset[axis]).context("negative image offset")?;
            let limit = (self.extent[axis] >> mip).max(1);
            let stride = block[axis];
            ensure!(
                len > 0
                    && len <= limit.saturating_sub(start)
                    && start.is_multiple_of(stride)
                    && (len.is_multiple_of(stride) || start + len == limit),
                "invalid copy on axis {axis}, start {start}, length {len}, mip {mip} limit {limit}, block {stride}"
            );
            size = size
                .checked_mul(u64::from(len.div_ceil(stride)))
                .context("copy footprint overflow")?;
        }
        Ok(size)
    }
}
