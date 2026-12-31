//! Screen-sized persistent targets and dynamically interval-packed transient targets.

mod descriptors;

pub use descriptors::{BuiltInTransient, HiZLayout};

use crate::blackboard::{MAX_BLOOM_MIPS, RenderImageResource};
use crate::gpu_scene::transient_pools::{
    TransientBufferPool, TransientTargetPool, TransientTargetRepack,
};
use crate::rdg::transient::TransientLifetimePlan;
use anyhow::Result;
use descriptors::all_transient_descs;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferHandle, BufferUsage, Extent2D, Format, ImageAspect,
    ImageBarrierDesc, ImageHandle, ImageLayout, ImageUsage, StageFlags, WHOLE_SIZE,
};
use engine_rhi_vulkan::{
    BindlessHeap, DeferredDeletionQueue, GpuBuffer, GpuImage, MemoryClass, MemoryLocation,
    VulkanDevice,
};
use std::{collections::HashMap, sync::Arc};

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

    /// Repack the dynamic transient image pool in place whenever the graph topology,
    /// Pass-level lifetimes, or `--rdg-extend-lifetimes` setting changes (reusing pooled heaps & cache).
    pub(crate) fn ensure_transient_plan(
        &mut self,
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        deletions: &DeferredDeletionQueue,
        plan: &TransientLifetimePlan,
        retire_timeline: u64,
        config_hash: u64,
    ) -> Result<()> {
        self.transient_buffers.get_mut().unwrap().prepare(
            device,
            deletions,
            retire_timeline,
            config_hash,
            plan.extend_lifetimes,
        )?;
        if !self.transient.prepare_plan(plan, config_hash) {
            return Ok(());
        }
        let descs = all_transient_descs(device, Some(plan));
        let mut refined = plan.clone();
        refined
            .pass_image_intervals
            .clone_from(&self.transient.observed_intervals);
        self.transient.repack(TransientTargetRepack {
            device,
            bindless,
            deletions,
            input_extent: [self.width, self.height],
            display_extent: [self.display_width, self.display_height],
            descs: &descs,
            plan: Some(&refined),
            retire_tl: retire_timeline,
        })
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
        let make_color = |name, [iw, ih]: [u32; 2], usage| {
            GpuImage::new_2d(
                Arc::clone(&device),
                engine_rhi::RhiImageDesc {
                    name,
                    width: iw,
                    height: ih,
                    format: rgba,
                    usage,
                    aspect: ImageAspect::COLOR,
                    mip_levels: 1,
                    memory_class: MemoryClass::Target as u8,
                },
            )
        };
        let gbuf_normal = make_color("GBuf_Normal", full, compute_s_u)?;
        let depth = GpuImage::new_2d(
            Arc::clone(&device),
            engine_rhi::RhiImageDesc {
                name: "Depth_ReverseZ",
                width: w,
                height: h,
                format: Format::D32Sfloat,
                usage: ImageUsage::DEPTH_STENCIL_ATTACHMENT,
                aspect: ImageAspect::DEPTH,
                mip_levels: 1,
                memory_class: MemoryClass::Target as u8,
            },
        )?;
        let motion = make_color("MotionVectors", full, compute_s_u)?;

        let hiz_layout = HiZLayout::for_extent(w, h);
        let pixels = u64::from(w) * u64::from(h);
        let vis_buf = |name, bytes, usage| {
            GpuBuffer::new(
                Arc::clone(&device),
                MemoryClass::Visibility,
                name,
                bytes,
                usage,
                MemoryLocation::GpuOnly,
            )
        };
        let vis64_buf = vis_buf(
            "VisBuffer64",
            pixels * 8,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST | BufferUsage::TRANSFER_SRC,
        )?;
        let surface_buf = vis_buf("SurfaceIdentity", pixels * 4, BufferUsage::STORAGE_BUFFER)?;
        let mat_pixel_list_buf = vis_buf("MatPixelList", pixels * 4, BufferUsage::STORAGE_BUFFER)?;
        let shading_mask_bytes = (w.div_ceil(8) as u64) * (h.div_ceil(8) as u64) * 32;
        let shading_mask_buf = vis_buf(
            "ShadingMask4Bit",
            shading_mask_bytes,
            BufferUsage::STORAGE_BUFFER,
        )?;
        let hiz_pyramid_buf = vis_buf(
            "HiZPyramidBuf",
            u64::from(hiz_layout.total_floats) * 4,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
        )?;
        let taa0 = make_color(
            "TaaHistory_0",
            display,
            compute_s_u | ImageUsage::TRANSFER_DST,
        )?;
        let taa1 = make_color(
            "TaaHistory_1",
            display,
            compute_s_u | ImageUsage::TRANSFER_DST,
        )?;
        let readback_rgba8 = GpuBuffer::new(
            Arc::clone(&device),
            MemoryClass::Readback,
            "LdrReadback",
            u64::from(display[0]) * u64::from(display[1]) * 4,
            BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuToCpu,
        )?;

        init_persistent_targets(
            &device,
            [taa0.handle, taa1.handle],
            [hiz_pyramid_buf.handle, vis64_buf.handle],
        )?;

        // The transient pool is the last fallible step. No persistent or
        // guide descriptor has been published if it fails.
        let guides = crate::reconstruction::PendingGuides::allocate(&device, resolve)?;
        let descs = all_transient_descs(&device, plan);
        let transient =
            TransientTargetPool::allocate(&device, bindless, full, display, &descs, plan)?;

        let guides = guides.map(|set| set.publish(bindless));
        let slots = register_target_slots(bindless, &gbuf_normal, &motion, &[&taa0, &taa1]);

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

fn init_persistent_targets(
    device: &VulkanDevice,
    history_images: [ImageHandle; 2],
    zero_buffers: [BufferHandle; 2],
) -> Result<()> {
    device.immediate_submit(|enc| {
        let plan = BarrierPlan {
            image_barriers: history_images
                .into_iter()
                .map(|img| {
                    ImageBarrierDesc::full_range(
                        img,
                        ImageAspect::COLOR,
                        (
                            StageFlags::TOP_OF_PIPE,
                            AccessFlags::NONE,
                            ImageLayout::Undefined,
                        ),
                        (
                            StageFlags::COMPUTE_SHADER,
                            AccessFlags::SHADER_SAMPLED_READ,
                            ImageLayout::ShaderReadOnlyOptimal,
                        ),
                    )
                })
                .collect(),
            ..Default::default()
        };
        enc.pipeline_barrier(&plan);
        for buf in zero_buffers {
            enc.fill_buffer(buf, 0, WHOLE_SIZE, 0);
        }
    })
}

fn register_target_slots(
    bindless: &BindlessHeap,
    gbuf_normal: &GpuImage,
    motion: &GpuImage,
    taa: &[&GpuImage; 2],
) -> TargetBindlessSlots {
    let ro = ImageLayout::ShaderReadOnlyOptimal;
    TargetBindlessSlots {
        gbuf_normal_s: bindless.register_sampled_image(gbuf_normal.view, ro),
        gbuf_normal_u: bindless.register_storage_image(gbuf_normal.view),
        motion_s: bindless.register_sampled_image(motion.view, ro),
        motion_u: bindless.register_storage_image(motion.view),
        taa_s: [
            bindless.register_sampled_image(taa[0].view, ro),
            bindless.register_sampled_image(taa[1].view, ro),
        ],
        taa_u: [
            bindless.register_storage_image(taa[0].view),
            bindless.register_storage_image(taa[1].view),
        ],
    }
}
