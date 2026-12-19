//! Typed data exchanged through the render blackboard. Only shared signal
//! contracts belong here. Producer-private resources stay in their feature.
use crate::{
    FeatureStorage, FrameRenderTargets, GpuSceneCache, GpuSystemGraph, RdgBufferId, RdgBufferUsage,
    RdgImageId, RenderBlackboard,
};
use anyhow::Result;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferHandle, BufferUsage, Format, ImageAspect, ImageBarrierDesc,
    ImageLayout, ImageUsage, StageFlags, WHOLE_SIZE,
};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, MemoryClass, MemoryLocation, VulkanDevice,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub struct ComputeBuffer {
    pub id: RdgBufferId,
    pub address: u64,
    pub fresh: bool,
}
/// Camera-relative local light lists and global prefix, in layout::LIGHT_GRID
/// order. The producer owns the choice of broad phase and any scratch space.
#[derive(Clone, Copy)]
pub struct CameraLightGrid {
    pub id: RdgBufferId,
    pub address: u64,
}

/// Scene-linear reflected diffuse light plus emission (RGB9E5 per pixel).
/// Never contains camera-facing highlights, ambient or indirect light. Only
/// published when a secondary lighting consumer requests screen hit shading.
#[derive(Clone, Copy)]
pub struct DiffuseExitance(pub ComputeBuffer);

impl crate::RenderBlackboard {
    pub fn read_light_grid(
        &self,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> anyhow::Result<u64> {
        let grid = self.get_custom::<CameraLightGrid>().ok_or_else(|| {
            anyhow::anyhow!("light grid provider must publish the requested camera grid")
        })?;
        buffers.push((grid.id, RdgBufferUsage::ComputeStorageRead));
        Ok(grid.address)
    }

    pub fn read_exitance(
        &self,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> anyhow::Result<u64> {
        let signal = self.get_custom::<DiffuseExitance>().ok_or_else(|| {
            anyhow::anyhow!("lighting provider must publish the requested diffuse exitance")
        })?;
        buffers.push((signal.0.id, RdgBufferUsage::ComputeStorageRead));
        Ok(signal.0.address)
    }

    /// Shared by primary and secondary surface loaders.
    pub fn gbuffer_slots(&self, graph: &GpuSystemGraph) -> u32 {
        let albedo = graph.image_info(self.gbuf_albedo).sampled_slot;
        let normal = graph.image_info(self.gbuf_normal).sampled_slot;
        debug_assert!(albedo <= 0xffff && normal <= 0xffff);
        albedo | (normal << 16)
    }
}

/// RGB9E5 environment specular at the receiver. Kept out of the diffuse filter.
#[derive(Clone, Copy)]
pub struct SkySpecular(pub ComputeBuffer);

#[derive(Clone, Copy)]
pub struct FilteredShadow(pub ComputeBuffer);
/// Optional per-pixel diffuse guide, packed as two half floats.
/// X is the effective first-hit distance in meters (65504 for none).
/// Y is an occlusion-change response in [0, 1], independent of vendor.
#[derive(Clone, Copy)]
pub struct DiffuseSignal(pub ComputeBuffer);

#[derive(Clone, Copy)]
pub struct SpecularSignal {
    pub samples: ComputeBuffer,
    /// Raw trace uses uint2. Reconstructed samples add a uint2 surface guide.
    pub temporal: bool,
    /// Optional 32-byte paths including each measured ray direction. The
    /// temporal pass can verify endpoints when rays differ from a mirror.
    pub paths: Option<PixelHistory>,
}

#[derive(Clone, Copy)]
pub struct PixelHistory {
    pub previous: Option<ComputeBuffer>,
    pub current: ComputeBuffer,
}
impl PixelHistory {
    pub fn previous_address(&self) -> u64 {
        self.previous.map_or(0, |p| p.address)
    }
    /// Read an already produced pair in a later pass, without republishing it.
    pub fn read_pair(self, buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>) -> [u64; 2] {
        if let Some(previous) = self.previous {
            buffers.push((previous.id, RdgBufferUsage::ComputeStorageRead));
        }
        buffers.push((self.current.id, RdgBufferUsage::ComputeStorageRead));
        [self.previous_address(), self.current.address]
    }
    pub fn declare(
        &self,
        rdg: &mut GpuSystemGraph,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        use crate::RdgBufferUsage as Access;
        if let Some(previous) = self.previous {
            buffers.push((previous.id, Access::ComputeStorageRead));
        }
        buffers.push((self.current.id, Access::ComputeStorageWrite));
        rdg.mark_external_buffer_output(self.current.id);
    }
}

/// The first 32 bytes of each 48-byte record are position/tag and
/// normal/depth. Nonpositive depth marks an empty slot. No queue offsets,
/// history layout or filtering decisions are exposed to cache providers.
#[derive(Clone, Copy)]
pub struct ScreenProbeSeeds {
    pub samples: ComputeBuffer,
    pub count: u32,
}

/// Read-only handle published after the world-space light update.
/// The directory, geometry and lighting records share one GPU allocation.
#[derive(Clone, Copy)]
pub struct LightingCacheFrame {
    pub cache: ComputeBuffer,
}

/// Available only when directional probes have finished updating.
#[derive(Clone, Copy)]
pub struct DirectionalCache(pub ComputeBuffer);

impl ComputeBuffer {
    pub fn clear(&self, rdg: &mut GpuSystemGraph, pass: &'static str) {
        rdg.fill_buffer(pass, self.id, 0);
    }
}

/// Frame-local RDG handles published by `render-shadow` ONLY when VSM is active.
/// When ray-traced primary shadows are active, VSM allocates zero GPU memory.
#[derive(Clone, Copy)]
pub struct VsmResources {
    pub pool: RdgImageId,
    pub far_map: RdgImageId,
    pub mapping_buf: BufferHandle,
    pub mapping_bda: u64,
}

/// Frame-local RDG handles for the fixed-resolution SkyAtmosphere LUTs and L2 SH irradiance.
#[derive(Clone, Copy)]
pub struct SkyResources {
    pub transmittance: RdgImageId,
    pub multiscatter: RdgImageId,
    pub cloud_field: RdgImageId,
    pub view: RdgImageId,
    pub aerial: RdgImageId,
    pub prefilter: RdgImageId,
    pub sky_sh_handle: BufferHandle,
    pub sky_sh_bda: u64,
}

/// Dirty-tracking key for Sky/Atmosphere LUT passes (`SkyView`, `SkyIrradiance`, `SkyPrefilter`)
/// so unchanged clear-sky frames skip redundant AsyncCompute recomputation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkyLutDirtyKey {
    pub sun_bits: [u32; 4],
    pub moon_bits: [u32; 4],
    pub cam_altitude_m: i32,
    pub primary_light_bits: [u32; 8],
    pub clouds_enabled: bool,
}

#[derive(Default)]
pub struct SkyDynamicCache {
    pub last_key: Option<SkyLutDirtyKey>,
    pub prefilter_remaining_bands: u8,
}

/// Persistent fixed-resolution SkyAtmosphere LUTs + L2 SH buffer stored in `FeatureStorage`.
/// Survives viewport resize without reallocation.
pub struct SkyState {
    pub transmittance: GpuImage,
    pub multiscatter: GpuImage,
    pub cloud_field: GpuImage,
    pub view: GpuImage,
    pub aerial: GpuImage,
    pub prefilter: GpuImage,
    pub sky_sh_buf: GpuBuffer,
    pub transmittance_s: u32,
    pub transmittance_u: u32,
    pub multiscatter_s: u32,
    pub multiscatter_u: u32,
    pub cloud_field_s: u32,
    pub cloud_field_u: u32,
    pub view_s: u32,
    pub view_u: u32,
    pub aerial_s: u32,
    pub aerial_u: u32,
    pub prefilter_s: u32,
    pub prefilter_u: u32,
    /// `cs_transmittance` and `cs_multiscatter` depend solely on compile-time physical
    /// atmosphere constants; bake once per `SkyState` lifetime.
    pub transmittance_baked: AtomicBool,
    pub multiscatter_baked: AtomicBool,
    pub dynamic_cache: Mutex<SkyDynamicCache>,
}

impl SkyState {
    pub fn get(scene: &GpuSceneCache) -> Result<Arc<Self>> {
        Self::get_from(&scene.device, &scene.bindless, &scene.features)
    }

    pub fn get_from(
        device: &Arc<VulkanDevice>,
        bindless: &BindlessHeap,
        features: &FeatureStorage,
    ) -> Result<Arc<Self>> {
        features.get_or_init(|| {
            let usage = ImageUsage::SAMPLED | ImageUsage::STORAGE;
            let rgba = Format::R16G16B16A16Sfloat;
            let make = |name, [w, h]: [u32; 2]| {
                GpuImage::new_2d(
                    Arc::clone(device),
                    MemoryClass::Target,
                    name,
                    w,
                    h,
                    rgba,
                    usage,
                    ImageAspect::COLOR,
                    1,
                )
            };
            let transmittance = make("SkyTransmittanceLut_256x64", [256, 64])?;
            let multiscatter = make("SkyMultiScatterLut_32x32", [32, 32])?;
            let cloud_field = make("CloudField_256x256", [256, 256])?;
            let view = make("SkyViewLut_192x108", [192, 108])?;
            let aerial = make("SkyAerialLut_1024x32", [1024, 32])?;
            let prefilter = make("SkyPrefilterEnv_256x64", [256, 64])?;
            let sky_sh_buf = GpuBuffer::new(
                Arc::clone(device),
                MemoryClass::Scene,
                "RealTimeSkyLightSH_256B",
                256,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?;

            device.immediate_submit(|enc| {
                enc.fill_buffer(sky_sh_buf.handle, 0, WHOLE_SIZE, 0);
                let plan = BarrierPlan {
                    image_barriers: [
                        transmittance.handle,
                        multiscatter.handle,
                        cloud_field.handle,
                        view.handle,
                        aerial.handle,
                        prefilter.handle,
                    ]
                    .into_iter()
                    .map(|img| ImageBarrierDesc {
                        image: img,
                        aspect: ImageAspect::COLOR,
                        base_mip: 0,
                        mip_count: 1,
                        base_layer: 0,
                        layer_count: 1,
                        src_stage: StageFlags::TOP_OF_PIPE,
                        src_access: AccessFlags::NONE,
                        dst_stage: StageFlags::COMPUTE_SHADER,
                        dst_access: AccessFlags::SHADER_SAMPLED_READ,
                        old_layout: ImageLayout::Undefined,
                        new_layout: ImageLayout::ShaderReadOnlyOptimal,
                    })
                    .collect(),
                    ..Default::default()
                };
                enc.pipeline_barrier(&plan);
            })?;

            let ro = ImageLayout::ShaderReadOnlyOptimal;
            Ok(Self {
                transmittance_s: bindless.register_sampled_image(transmittance.view, ro),
                transmittance_u: bindless.register_storage_image(transmittance.view),
                multiscatter_s: bindless.register_sampled_image(multiscatter.view, ro),
                multiscatter_u: bindless.register_storage_image(multiscatter.view),
                cloud_field_s: bindless.register_sampled_image(cloud_field.view, ro),
                cloud_field_u: bindless.register_storage_image(cloud_field.view),
                view_s: bindless.register_sampled_image(view.view, ro),
                view_u: bindless.register_storage_image(view.view),
                aerial_s: bindless.register_sampled_image(aerial.view, ro),
                aerial_u: bindless.register_storage_image(aerial.view),
                prefilter_s: bindless.register_sampled_image(prefilter.view, ro),
                prefilter_u: bindless.register_storage_image(prefilter.view),
                transmittance,
                multiscatter,
                cloud_field,
                view,
                aerial,
                prefilter,
                sky_sh_buf,
                transmittance_baked: AtomicBool::new(false),
                multiscatter_baked: AtomicBool::new(false),
                dynamic_cache: Mutex::new(SkyDynamicCache::default()),
            })
        })
    }

    /// Idempotently register the persistent Sky LUT images into `rdg` and publish `SkyResources`.
    pub fn bind_frame(
        scene: &GpuSceneCache,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<SkyResources> {
        if let Some(&existing) = bb.get_custom::<SkyResources>() {
            return Ok(existing);
        }
        let state = Self::get(scene)?;
        let ro = ImageLayout::ShaderReadOnlyOptimal;
        let transmittance = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &state.transmittance,
                state.transmittance_s,
                state.transmittance_u,
            ),
            ro,
        );
        let multiscatter = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &state.multiscatter,
                state.multiscatter_s,
                state.multiscatter_u,
            ),
            ro,
        );
        let cloud_field = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &state.cloud_field,
                state.cloud_field_s,
                state.cloud_field_u,
            ),
            ro,
        );
        let view = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(&state.view, state.view_s, state.view_u),
            ro,
        );
        let aerial = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(&state.aerial, state.aerial_s, state.aerial_u),
            ro,
        );
        let prefilter = rdg.register_image(
            FrameRenderTargets::as_rdg_resource(
                &state.prefilter,
                state.prefilter_s,
                state.prefilter_u,
            ),
            ro,
        );
        rdg.name_image(transmittance, "sky_transmittance");
        rdg.name_image(multiscatter, "sky_multiscatter");
        rdg.name_image(cloud_field, "cloud_field");
        rdg.name_image(view, "sky_view");
        rdg.name_image(aerial, "sky_aerial");
        rdg.name_image(prefilter, "sky_prefilter");
        rdg.name_buffer(state.sky_sh_buf.handle, "sky_sh_buf");
        let res = SkyResources {
            transmittance,
            multiscatter,
            cloud_field,
            view,
            aerial,
            prefilter,
            sky_sh_handle: state.sky_sh_buf.handle,
            sky_sh_bda: state.sky_sh_buf.device_address,
        };
        bb.insert_custom(res);
        Ok(res)
    }

    #[inline]
    pub fn transmittance_ready(&self) -> bool {
        self.transmittance_baked.load(Ordering::Acquire)
    }

    #[inline]
    pub fn mark_transmittance_baked(&self) {
        self.transmittance_baked.store(true, Ordering::Release);
    }

    #[inline]
    pub fn multiscatter_ready(&self) -> bool {
        self.multiscatter_baked.load(Ordering::Acquire)
    }

    #[inline]
    pub fn mark_multiscatter_baked(&self) {
        self.multiscatter_baked.store(true, Ordering::Release);
    }
}

/// Persistent 64-bin log-luminance auto-exposure histogram & adapted EV buffer (272 B),
/// lazily allocated in `FeatureStorage` only when automatic exposure is enabled.
pub struct ExposureState {
    pub buffer: GpuBuffer,
}

impl ExposureState {
    pub fn get(scene: &GpuSceneCache) -> Result<Arc<Self>> {
        scene.features.get_or_init(|| {
            let buffer = GpuBuffer::new(
                Arc::clone(&scene.device),
                MemoryClass::Scene,
                "AutoExposureHistogram64_272B",
                272,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?;
            scene.device.immediate_submit(|enc| {
                enc.fill_buffer(buffer.handle, 0, WHOLE_SIZE, 0);
            })?;
            Ok(Self { buffer })
        })
    }
}
