//! Hi-Z pyramid layout and declarative descriptors for built-in transient render targets.

use crate::blackboard::MAX_BLOOM_MIPS;
use crate::rdg::transient::{TransientExtent, TransientImageDesc, TransientLifetimePlan};
use engine_rhi::{Format, ImageUsage};
use engine_rhi_vulkan::VulkanDevice;

/// Flat BDA Reverse-Z Furthest-Depth Hi-Z Pyramid mip-chain layout (`mip 0` = half-res down to `1×1` + 24-float footer).
#[derive(Clone, Debug)]
pub struct HiZLayout {
    pub mip0_width: u32,
    pub mip0_height: u32,
    /// `(width, height, float_offset)` for each mip level starting at half-res.
    pub mips: Vec<(u32, u32, u32)>,
    pub footer_offset: u32,
    /// Same level offsets as the culling pyramid. Reverse Z stores maxima here.
    pub nearest_offset: u32,
    pub total_floats: u32,
}

impl HiZLayout {
    pub fn for_extent(width: u32, height: u32) -> Self {
        let mut w = width.max(1).div_ceil(2);
        let mut h = height.max(1).div_ceil(2);
        let mip0_width = w.max(1);
        let mip0_height = h.max(1);
        let mut mips = Vec::with_capacity(14);
        let mut offset = 0u32;
        loop {
            mips.push((w, h, offset));
            offset += w * h;
            if w == 1 && h == 1 {
                break;
            }
            w = w.div_ceil(2).max(1);
            h = h.div_ceil(2).max(1);
        }
        let footer_offset = offset;
        let nearest_offset = (footer_offset + 24).next_multiple_of(4);
        let total_floats = nearest_offset + offset;
        Self {
            mip0_width,
            mip0_height,
            mips,
            footer_offset,
            nearest_offset,
            total_floats,
        }
    }
}

/// Stable indices of the 11 built-in transient targets inside `FrameRenderTargets::transient`.
/// Additional plugin-declared transient images follow at indices `>= BuiltInTransient::COUNT`.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltInTransient {
    GBufAlbedo = 0,
    HdrColor = 1,
    LdrOutput = 2,
    RawDirect = 3,
    Reflections = 4,
    BloomPyramid = 5,
    ShadowMask = 6,
    GtaoRaw = 7,
    GtaoFiltered = 8,
    ResolvedLighting = 9,
    RawIndirect = 10,
}

impl BuiltInTransient {
    pub const COUNT: usize = 11;

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Declarative descriptors for all 11 built-in transient targets.
    /// Physical memory offsets and heap aliasing are computed automatically by
    /// `pack_transient_intervals` from the compiled `RenderSystemGraph`.
    pub fn descriptors(bloom_format: Format) -> Vec<TransientImageDesc> {
        use crate::products::prod;
        use engine_core::system_graph::GraphProduct;
        let compute_s_u = ImageUsage::SAMPLED | ImageUsage::STORAGE;
        let rgba = Format::R16G16B16A16Sfloat;
        let mut ldr = TransientImageDesc::color_2d(
            "LdrOutput_RGBA8",
            TransientExtent::Display,
            Format::R8G8B8A8Unorm,
            compute_s_u | ImageUsage::TRANSFER_SRC,
            &[prod::Ldr::NAME],
        );
        ldr.external_output = true;

        let mut bloom = TransientImageDesc::color_2d(
            "BloomPyramid",
            TransientExtent::HalfDisplay,
            bloom_format,
            compute_s_u,
            &[
                prod::Bloom0::NAME,
                prod::Bloom1::NAME,
                prod::Bloom2::NAME,
                prod::Bloom3::NAME,
                prod::Bloom4::NAME,
                prod::Bloom5::NAME,
            ],
        );
        bloom.mip_levels = 0;
        bloom.max_mips = MAX_BLOOM_MIPS as u32;
        bloom.per_mip_views = true;

        vec![
            TransientImageDesc::color_2d(
                "GBuf_Albedo",
                TransientExtent::FullInput,
                rgba,
                compute_s_u,
                &[prod::GBuffer::NAME],
            ),
            TransientImageDesc::color_2d(
                "HdrColor",
                TransientExtent::FullInput,
                rgba,
                compute_s_u | ImageUsage::COLOR_ATTACHMENT,
                &[prod::Hdr::NAME],
            ),
            ldr,
            TransientImageDesc::color_2d(
                "RawDirect",
                TransientExtent::FullInput,
                rgba,
                compute_s_u,
                &[prod::Direct::NAME],
            ),
            TransientImageDesc::color_2d(
                "ScreenReflections",
                TransientExtent::FullInput,
                rgba,
                compute_s_u,
                &[
                    prod::ReflectedLighting::NAME,
                    prod::TransmittedLighting::NAME,
                ],
            ),
            bloom,
            TransientImageDesc::color_2d(
                "ShadowMaskSlot",
                TransientExtent::FullInput,
                Format::R8Unorm,
                compute_s_u,
                &[prod::ShadowMask::NAME],
            ),
            TransientImageDesc::color_2d(
                "GtaoRaw_HalfRes",
                TransientExtent::HalfInput,
                rgba,
                compute_s_u,
                &[prod::RawAO::NAME],
            ),
            TransientImageDesc::color_2d(
                "GtaoFiltered_HalfRes",
                TransientExtent::HalfInput,
                rgba,
                compute_s_u,
                &[prod::AO::NAME],
            ),
            TransientImageDesc::color_2d(
                "ResolvedLighting",
                TransientExtent::FullInput,
                rgba,
                compute_s_u,
                &[
                    prod::ResolvedLighting::NAME,
                    prod::ReflectedLighting::NAME,
                    prod::TransmittedLighting::NAME,
                ],
            ),
            TransientImageDesc::color_2d(
                "RawIndirect",
                TransientExtent::FullInput,
                rgba,
                compute_s_u,
                &[prod::Indirect::NAME],
            ),
        ]
    }
}

pub(super) fn all_transient_descs(
    device: &VulkanDevice,
    plan: Option<&TransientLifetimePlan>,
) -> Vec<TransientImageDesc> {
    let bloom_fmt = if device.capabilities().r11g11b10_storage {
        Format::B10G11R11UfloatPack32
    } else {
        Format::R16G16B16A16Sfloat
    };
    let mut descs = BuiltInTransient::descriptors(bloom_fmt);
    if let Some(plan) = plan {
        descs.extend(plan.custom_images.iter().cloned());
    }
    descs
}
