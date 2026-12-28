//! Screen-sized persistent targets and dynamically interval-packed transient targets.
use crate::blackboard::{MAX_BLOOM_MIPS, RenderImageResource};
use crate::gpu_scene::transient_pools::{TransientBufferPool, TransientTargetPool};
use crate::rdg::transient::{TransientExtent, TransientImageDesc, TransientLifetimePlan};
use anyhow::Result;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferUsage, Extent2D, Format, ImageAspect, ImageBarrierDesc,
    ImageLayout, ImageUsage, StageFlags, WHOLE_SIZE,
};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MemoryClass, MemoryLocation,
    VulkanDevice,
};
use std::{collections::HashMap, sync::Arc};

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

/// Bindless descriptor slots for the persistent (non-aliased) screen targets.
#[derive(Clone, Copy, Debug)]
pub struct TargetBindlessSlots {
    pub gbuf_normal_s: u32,
    pub gbuf_normal_u: u32,
    pub motion_s: u32,
    pub motion_u: u32,
    pub taa_s: [u32; 2],
    pub taa_u: [u32; 2],
}

/// Persistent named compute buffer paired with its last-accessed frame ID for 32-frame LRU GC.
pub(crate) struct CachedComputeBuffer {
    pub buffer: GpuBuffer,
    pub last_used_frame: u64,
}

/// Resolution-dependent persistent images, dynamically packed transient image & buffer pools,
/// and visibility buffers.
pub struct FrameRenderTargets {
    pub(crate) compute_buffers: std::sync::Mutex<HashMap<&'static str, CachedComputeBuffer>>,
    /// Runtime type guard ensuring two features never alias a named buffer with incompatible element types.
    #[cfg(debug_assertions)]
    pub(crate) compute_buffer_types: std::sync::Mutex<HashMap<&'static str, std::any::TypeId>>,
    /// Pass-level dynamically aliased single-frame scratch buffers (shared linear `TransientMemoryHeap`).
    pub(crate) transient_buffers: std::sync::Mutex<TransientBufferPool>,
    pub width: u32,
    pub height: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub guides: Option<crate::reconstruction::GuideImages>,
    pub gbuf_normal: GpuImage,
    pub depth: GpuImage,
    pub motion: GpuImage,
    pub taa_history: [GpuImage; 2],
    /// Dynamically interval-packed transient targets (11 built-ins + any plugin declarations).
    pub transient: TransientTargetPool,
    pub readback_rgba8: GpuBuffer,
    pub readback_visibility: Option<GpuBuffer>,
    /// Canonical 64-bit Visibility Buffer (`uint64_t[W*H]`: high 32b = Reverse-Z depth, low 32b = vis_id).
    pub vis64_buf: GpuBuffer,
    pub surface_buf: GpuBuffer,
    /// Packed 4-bit/pixel 8×8-tile ShadingMask (`8 uints / tile = 0.5 B/px`).
    pub shading_mask_buf: GpuBuffer,
    /// One packed coordinate per visible pixel at the internal extent.
    pub mat_pixel_list_buf: GpuBuffer,
    /// Flat BDA Hi-Z pyramid buffer (`mips[0..N]` + camera footer) for Two-Pass Hi-Z Occlusion Culling.
    pub hiz_pyramid_buf: GpuBuffer,
    pub hiz_layout: HiZLayout,
    pub slots: TargetBindlessSlots,
}

impl FrameRenderTargets {
    /// Safely retire all persistent, transient, and reconstruction bindless descriptor slots
    /// and GPU allocations onto `deletions` at `retire_timeline` (zero slot leak on resize!).
    pub fn retire(
        self,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        retire_timeline: u64,
    ) {
        let Self {
            compute_buffers,
            #[cfg(debug_assertions)]
            compute_buffer_types: _,
            transient_buffers,
            width: _,
            height: _,
            display_width: _,
            display_height: _,
            guides,
            gbuf_normal,
            depth,
            motion,
            taa_history,
            transient,
            readback_rgba8,
            readback_visibility,
            vis64_buf,
            surface_buf,
            shading_mask_buf,
            mat_pixel_list_buf,
            hiz_pyramid_buf,
            hiz_layout: _,
            slots,
        } = self;
        bindless.retire_sampled_image(slots.gbuf_normal_s, retire_timeline);
        bindless.retire_storage_image(slots.gbuf_normal_u, retire_timeline);
        bindless.retire_sampled_image(slots.motion_s, retire_timeline);
        bindless.retire_storage_image(slots.motion_u, retire_timeline);
        for i in 0..2 {
            bindless.retire_sampled_image(slots.taa_s[i], retire_timeline);
            bindless.retire_storage_image(slots.taa_u[i], retire_timeline);
        }
        if let Some(g) = &guides {
            g.retire_slots(bindless, retire_timeline);
        }
        transient.retire(bindless, deletions, retire_timeline);
        deletions.push(
            retire_timeline,
            (
                compute_buffers,
                transient_buffers,
                guides,
                gbuf_normal,
                depth,
                motion,
                taa_history,
                readback_rgba8,
                readback_visibility,
                vis64_buf,
                surface_buf,
                shading_mask_buf,
                mat_pixel_list_buf,
                hiz_pyramid_buf,
            ),
        );
    }

    /// Retire any persistent `compute_buffers` entry untouched for more than `IDLE_FRAMES` frames
    /// (e.g., after toggling off GI / Radiance Cache / Denoiser) without waiting for window resize.
    pub(crate) fn gc_compute_buffers(
        &self,
        current_frame: u64,
        retire_timeline: u64,
        deletions: &DeferredDeletionQueue,
    ) {
        const IDLE_FRAMES: u64 = 32;
        let mut pool = self.compute_buffers.lock().unwrap();
        let expired: Vec<&'static str> = pool
            .iter()
            .filter_map(|(&name, entry)| {
                (current_frame.saturating_sub(entry.last_used_frame) > IDLE_FRAMES).then_some(name)
            })
            .collect();
        if expired.is_empty() {
            return;
        }
        #[cfg(debug_assertions)]
        let mut types = self.compute_buffer_types.lock().unwrap();
        for name in expired {
            if let Some(entry) = pool.remove(name) {
                deletions.push(retire_timeline, entry.buffer);
            }
            #[cfg(debug_assertions)]
            types.remove(name);
        }
    }

    /// Use the actual output image for presentation, readback and post effects.
    /// Geometry and lighting remain at the input width and height.
    pub fn display_extent(&self) -> Extent2D {
        let extent = self.ldr_image().extent;
        Extent2D {
            width: extent.width,
            height: extent.height,
        }
    }

    #[inline]
    pub fn ldr_image(&self) -> &GpuImage {
        &self
            .transient
            .get(BuiltInTransient::LdrOutput.index())
            .image
    }

    #[inline]
    pub fn bloom_image(&self) -> &GpuImage {
        &self
            .transient
            .get(BuiltInTransient::BloomPyramid.index())
            .image
    }

    #[inline]
    pub fn bloom_mip_levels(&self) -> u32 {
        self.bloom_image().mip_levels
    }

    #[inline]
    pub fn bloom_slots(&self) -> ([u32; MAX_BLOOM_MIPS], [u32; MAX_BLOOM_MIPS]) {
        let bloom = self.transient.get(BuiltInTransient::BloomPyramid.index());
        let mut s = [u32::MAX; MAX_BLOOM_MIPS];
        let mut u = [u32::MAX; MAX_BLOOM_MIPS];
        for (i, (&ss, &uu)) in bloom
            .mip_sampled_slots
            .iter()
            .zip(bloom.mip_storage_slots.iter())
            .take(MAX_BLOOM_MIPS)
            .enumerate()
        {
            s[i] = ss;
            u[i] = uu;
        }
        (s, u)
    }

    /// The diagnostic buffer is only used by submit-and-wait frames. No live
    /// packet can still reference the previous allocation when disabling it.
    pub(crate) fn visibility_capture(
        &mut self,
        device: &Arc<VulkanDevice>,
        enabled: bool,
    ) -> Result<()> {
        if !enabled {
            self.readback_visibility = None;
        } else if self.readback_visibility.is_none() {
            self.readback_visibility = Some(GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Readback,
                "VisibilityReadback",
                self.vis64_buf.size,
                BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuToCpu,
            )?);
        }
        Ok(())
    }

    fn all_transient_descs(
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

    /// Repack the dynamic transient image pool in place whenever the graph topology,
    /// Pass-level lifetimes, or `--rdg-extend-lifetimes` setting changes (reusing pooled heaps & cache).
    pub(crate) fn ensure_transient_plan(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        plan: &TransientLifetimePlan,
        retire_timeline: u64,
    ) -> Result<()> {
        if self.transient.topology_hash == plan.topology_hash {
            return Ok(());
        }
        self.transient.reset_observed_intervals();
        let descs = Self::all_transient_descs(device, Some(plan));
        self.transient.repack(
            device,
            bindless,
            deletions,
            [self.width, self.height],
            [self.display_width, self.display_height],
            &descs,
            Some(plan),
            retire_timeline,
        )?;
        Ok(())
    }

    /// Refine transient target aliasing using exact Pass-level intervals observed from `GpuPlan`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe_transient_images(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        base_plan: &TransientLifetimePlan,
        retire_timeline: u64,
        config_hash: u64,
        observed: &crate::ObservedPassLifetimes,
    ) -> Result<()> {
        let descs = Self::all_transient_descs(device, Some(base_plan));
        self.transient.observe_and_repack(
            device,
            bindless,
            deletions,
            [self.width, self.height],
            [self.display_width, self.display_height],
            &descs,
            base_plan,
            retire_timeline,
            config_hash,
            observed,
        )?;
        Ok(())
    }

    pub fn new(
        device: Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        resolve: &crate::reconstruction::Reconstruction,
        plan: Option<&TransientLifetimePlan>,
    ) -> Result<Self> {
        let [width, height] = resolve.input;
        let display = resolve.output;
        let w = width.max(16);
        let h = height.max(16);
        // Pixel coordinates are stored as two u16s and the prefix sum runs
        // over u32s. Validate before allocating any resolution-dependent data.
        anyhow::ensure!(
            w <= u32::from(u16::MAX)
                && h <= u32::from(u16::MAX)
                && display.iter().all(|&x| x <= u32::from(u16::MAX)),
            "render extent {w}x{h} exceeds packed visibility coordinates"
        );
        let compute_s_u = ImageUsage::SAMPLED | ImageUsage::STORAGE;

        let full = [w, h];
        let rgba = Format::R16G16B16A16Sfloat;
        let persistent = |class, name, [width, height]: [u32; 2], format| {
            GpuImage::new_2d(
                Arc::clone(&device),
                class,
                name,
                width,
                height,
                format,
                compute_s_u,
                ImageAspect::COLOR,
                1,
            )
        };
        let gbuf_normal = persistent(MemoryClass::Target, "GBuf_Normal", full, rgba)?;
        let depth = GpuImage::new_2d(
            Arc::clone(&device),
            MemoryClass::Target,
            "Depth_ReverseZ",
            w,
            h,
            Format::D32Sfloat,
            ImageUsage::DEPTH_STENCIL_ATTACHMENT,
            ImageAspect::DEPTH,
            1,
        )?;
        let motion = persistent(MemoryClass::Target, "MotionVectors", full, rgba)?;

        let descs = Self::all_transient_descs(&device, plan);
        let transient =
            TransientTargetPool::allocate(&device, bindless, full, display, &descs, plan)?;

        let hiz_layout = HiZLayout::for_extent(w, h);
        let vis64_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "VisBuffer64",
            (w as u64) * (h as u64) * 8,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST | BufferUsage::TRANSFER_SRC,
            MemoryLocation::GpuOnly,
        )?;
        let surface_buf = GpuBuffer::new(
            device.clone(),
            MemoryClass::Visibility,
            "SurfaceIdentity",
            u64::from(w) * u64::from(h) * 4,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let mat_pixel_list_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "MatPixelList",
            u64::from(w) * u64::from(h) * 4,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let shading_mask_bytes = (w.div_ceil(8) as u64) * (h.div_ceil(8) as u64) * 32;
        let shading_mask_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "ShadingMask4Bit",
            shading_mask_bytes,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let hiz_pyramid_buf = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Visibility,
            "HiZPyramidBuf",
            (hiz_layout.total_floats as u64) * 4,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let history = |name| {
            GpuImage::new_2d(
                device.clone(),
                MemoryClass::Target,
                name,
                display[0],
                display[1],
                rgba,
                compute_s_u | ImageUsage::TRANSFER_DST,
                ImageAspect::COLOR,
                1,
            )
        };
        let taa0 = history("TaaHistory_0")?;
        let taa1 = history("TaaHistory_1")?;
        let readback_rgba8 = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Readback,
            "LdrReadback",
            u64::from(display[0]) * u64::from(display[1]) * 4,
            BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )?;

        // Transition initial persistent targets (TAA histories) cleanly!
        device.immediate_submit(|enc| {
            let plan = BarrierPlan {
                image_barriers: [taa0.handle, taa1.handle]
                    .into_iter()
                    .map(|img| {
                        ImageBarrierDesc::full_range(
                            img,
                            ImageAspect::COLOR,
                            StageFlags::TOP_OF_PIPE,
                            AccessFlags::NONE,
                            StageFlags::COMPUTE_SHADER,
                            AccessFlags::SHADER_SAMPLED_READ,
                            ImageLayout::Undefined,
                            ImageLayout::ShaderReadOnlyOptimal,
                        )
                    })
                    .collect(),
                ..Default::default()
            };
            enc.pipeline_barrier(&plan);
            enc.fill_buffer(hiz_pyramid_buf.handle, 0, WHOLE_SIZE, 0);
            enc.fill_buffer(vis64_buf.handle, 0, WHOLE_SIZE, 0);
        })?;

        // Allocate guides before registering bindless slots so any `?` error leaks zero slots.
        let guides = crate::reconstruction::GuideImages::allocate(&device, bindless, resolve)?;

        let ro = ImageLayout::ShaderReadOnlyOptimal;
        let slots = TargetBindlessSlots {
            gbuf_normal_s: bindless.register_sampled_image(gbuf_normal.view, ro),
            gbuf_normal_u: bindless.register_storage_image(gbuf_normal.view),
            motion_s: bindless.register_sampled_image(motion.view, ro),
            motion_u: bindless.register_storage_image(motion.view),
            taa_s: [
                bindless.register_sampled_image(taa0.view, ro),
                bindless.register_sampled_image(taa1.view, ro),
            ],
            taa_u: [
                bindless.register_storage_image(taa0.view),
                bindless.register_storage_image(taa1.view),
            ],
        };

        Ok(Self {
            width: w,
            height: h,
            display_width: display[0],
            display_height: display[1],
            guides,
            compute_buffers: Default::default(),
            #[cfg(debug_assertions)]
            compute_buffer_types: Default::default(),
            transient_buffers: Default::default(),
            gbuf_normal,
            depth,
            motion,
            taa_history: [taa0, taa1],
            transient,
            readback_rgba8,
            readback_visibility: None,
            vis64_buf,
            surface_buf,
            shading_mask_buf,
            mat_pixel_list_buf,
            hiz_pyramid_buf,
            hiz_layout,
            slots,
        })
    }

    pub fn as_rdg_resource(
        img: &GpuImage,
        sampled_slot: u32,
        storage_slot: u32,
    ) -> RenderImageResource {
        RenderImageResource {
            image: img.handle,
            view: img.view,
            format: img.format,
            aspect: img.aspect,
            extent: img.extent,
            mip_levels: img.mip_levels,
            array_layers: 1,
            sampled_slot,
            storage_slot,
        }
    }
}
