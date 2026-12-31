//! Typed data exchanged through the render blackboard. Only shared signal
//! contracts belong here. Producer-private resources stay in their feature.
use crate::{
    BlackboardSlot, GpuSceneCache, GpuSystemGraph, MemoryClass, MemoryLocation, RdgBufferId,
    RdgBufferUsage, RdgImageId, RenderBlackboard, RenderBuffer, RenderImage, prod,
};
use anyhow::Result;
use engine_core::system_graph::GraphProduct;
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferUsage, Format, ImageAspect, ImageBarrierDesc, ImageLayout,
    ImageUsage, StageFlags, WHOLE_SIZE,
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

impl BlackboardSlot for CameraLightGrid {
    type Product = prod::LightGrid;
    type Value = Self;
}

/// Scene-linear reflected diffuse light plus emission (RGB9E5 per pixel).
/// Never contains camera-facing highlights, ambient or indirect light. Only
/// published when a secondary lighting consumer requests screen hit shading.
#[derive(Clone, Copy)]
pub struct DiffuseExitance(pub ComputeBuffer);

impl BlackboardSlot for DiffuseExitance {
    type Product = prod::DiffuseExitance;
    type Value = Self;
}

impl crate::RenderBlackboard {
    pub fn read_light_grid(
        &self,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> anyhow::Result<u64> {
        let grid = self.slot::<CameraLightGrid>().ok_or_else(|| {
            anyhow::anyhow!("light grid provider must publish the requested camera grid")
        })?;
        buffers.push((grid.id, RdgBufferUsage::ComputeStorageRead));
        Ok(grid.address)
    }

    pub fn read_exitance(
        &self,
        buffers: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> anyhow::Result<u64> {
        let signal = self.slot::<DiffuseExitance>().ok_or_else(|| {
            anyhow::anyhow!("lighting provider must publish the requested diffuse exitance")
        })?;
        buffers.push((signal.0.id, RdgBufferUsage::ComputeStorageRead));
        Ok(signal.0.address)
    }

    /// Shared by primary and secondary surface loaders.
    pub fn gbuffer_slots(&self, graph: &GpuSystemGraph) -> u32 {
        let albedo = graph.image_info(self.gbuf_albedo).sampled_slot;
        let normal = graph.image_info(self.gbuf_normal).sampled_slot;
        crate::pack_u16_pair(albedo, normal)
    }
}

/// RGB9E5 environment specular at the receiver. Kept out of the diffuse filter.
#[derive(Clone, Copy)]
pub struct SkySpecular(pub ComputeBuffer);

impl BlackboardSlot for SkySpecular {
    type Product = prod::SkySpecular;
    type Value = Self;
}

#[derive(Clone, Copy)]
pub struct FilteredShadow(pub ComputeBuffer);

impl BlackboardSlot for FilteredShadow {
    type Product = prod::FilteredShadow;
    type Value = Self;
}

/// Optional per-pixel diffuse guide, packed as two half floats.
/// X is the effective first-hit distance in meters (65504 for none).
/// Y is an occlusion-change response in [0, 1], independent of vendor.
#[derive(Clone, Copy)]
pub struct DiffuseSignal(pub ComputeBuffer);

impl BlackboardSlot for DiffuseSignal {
    type Product = prod::DiffuseSignal;
    type Value = Self;
}

#[derive(Clone, Copy)]
pub struct SpecularSignal {
    pub samples: ComputeBuffer,
    /// Raw trace uses uint2. Reconstructed samples add a uint2 surface guide.
    pub temporal: bool,
    /// Optional 32-byte paths including each measured ray direction. The
    /// temporal pass can verify endpoints when rays differ from a mirror.
    pub paths: Option<PixelHistory>,
}

impl BlackboardSlot for SpecularSignal {
    type Product = prod::SpecularSignal;
    type Value = Self;
    const ALLOWED_WRITERS: &'static [&'static str] =
        &[prod::SpecularSignal::NAME, prod::FilteredSpecular::NAME];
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

impl BlackboardSlot for ScreenProbeSeeds {
    type Product = prod::GiSeeds;
    type Value = Self;
}

/// Read-only handle published after the world-space light update.
/// The directory, geometry and lighting records share one GPU allocation.
#[derive(Clone, Copy)]
pub struct LightingCacheFrame {
    pub cache: ComputeBuffer,
}

impl BlackboardSlot for LightingCacheFrame {
    type Product = prod::WorldCache;
    type Value = Self;
}

/// Available only when directional probes have finished updating.
#[derive(Clone, Copy)]
pub struct DirectionalCache(pub ComputeBuffer);

impl BlackboardSlot for DirectionalCache {
    type Product = prod::DirectionalCache;
    type Value = Self;
}

impl ComputeBuffer {
    pub fn clear(&self, rdg: &mut GpuSystemGraph, pass: &'static str) {
        rdg.fill_buffer(pass, self.id, 0);
    }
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
    pub sky_sh_id: RdgBufferId,
    pub sky_sh_bda: u64,
}

/// Dirty-tracking key for Sky/Atmosphere LUT passes (`SkyView`, `SkyIrradiance`, `SkyPrefilter`)
/// so unchanged clear-sky frames skip redundant AsyncCompute recomputation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkyLutDirtyKey {
    pub sun_bits: [u32; 4],
    pub moon_bits: [u32; 4],
    pub cam_altitude_m: i32,
    /// Ground height, horizon haze and night glow RGB (CPU cache key only).
    pub clear_atmosphere_bits: [u32; 5],
    pub primary_light_bits: [u32; 8],
    pub clouds_enabled: bool,
}

#[derive(Default)]
pub struct SkyDynamicCache {
    pub last_key: Option<SkyLutDirtyKey>,
    pub prefilter_remaining_bands: u8,
    pub cloud_field_coverage: Option<u32>,
}

/// Persistent fixed-resolution SkyAtmosphere LUTs + L2 SH buffer stored in `FeatureStorage`.
/// Survives viewport resize without reallocation. Zero Vulkan backend imports!
pub struct SkyState {
    pub transmittance: RenderImage,
    pub multiscatter: RenderImage,
    pub cloud_field: RenderImage,
    pub view: RenderImage,
    pub aerial: RenderImage,
    pub prefilter: RenderImage,
    pub sky_sh_buf: RenderBuffer,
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
        let rhi = Arc::clone(&scene.shared.rhi);
        scene.shared.features.get_or_init_with_retire(
            || {
                let usage = ImageUsage::SAMPLED | ImageUsage::STORAGE;
                let rgba = Format::R16G16B16A16Sfloat;
                let make = |name, [w, h]: [u32; 2]| {
                    scene.create_image_2d(engine_rhi::RhiImageDesc {
                        name,
                        width: w,
                        height: h,
                        format: rgba,
                        usage,
                        aspect: ImageAspect::COLOR,
                        mip_levels: 1,
                        memory_class: MemoryClass::Target as u8,
                    })
                };
                let transmittance = make("SkyTransmittanceLut_256x64", [256, 64])?;
                let multiscatter = make("SkyMultiScatterLut_32x32", [32, 32])?;
                let cloud_field = make("CloudField_256x256", [256, 256])?;
                let view = make("SkyViewLut_192x108", [192, 108])?;
                let aerial = make("SkyAerialLut_1024x32", [1024, 32])?;
                let prefilter = make("SkyPrefilterEnv_256x64", [256, 64])?;
                let sky_sh_buf = scene.create_buffer(
                    MemoryClass::Scene,
                    "RealTimeSkyLightSH_256B",
                    256,
                    BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                    MemoryLocation::GpuOnly,
                )?;

                scene.immediate_submit(|enc| {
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
                })?;

                let ro = ImageLayout::ShaderReadOnlyOptimal;
                let mut bindings = [
                    &transmittance,
                    &multiscatter,
                    &cloud_field,
                    &view,
                    &aerial,
                    &prefilter,
                ]
                .map(|image| engine_rhi::RhiImageBinding::paired(image.view(), ro));
                scene.register_images(&mut bindings)?;
                let [
                    transmittance_slots,
                    multiscatter_slots,
                    cloud_field_slots,
                    view_slots,
                    aerial_slots,
                    prefilter_slots,
                ] = bindings;
                Ok(Self {
                    transmittance_s: transmittance_slots.sampled_slot,
                    transmittance_u: transmittance_slots.storage_slot,
                    multiscatter_s: multiscatter_slots.sampled_slot,
                    multiscatter_u: multiscatter_slots.storage_slot,
                    cloud_field_s: cloud_field_slots.sampled_slot,
                    cloud_field_u: cloud_field_slots.storage_slot,
                    view_s: view_slots.sampled_slot,
                    view_u: view_slots.storage_slot,
                    aerial_s: aerial_slots.sampled_slot,
                    aerial_u: aerial_slots.storage_slot,
                    prefilter_s: prefilter_slots.sampled_slot,
                    prefilter_u: prefilter_slots.storage_slot,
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
            },
            move |sky, retire_tl| sky.retire_slots(rhi.as_ref(), retire_tl),
        )
    }

    /// Retire all 12 sampled/storage bindless LUT descriptor slots behind `retire_timeline`.
    pub fn retire_slots(&self, rhi: &dyn engine_rhi::RhiDevice, retire_timeline: u64) {
        for slot in [
            self.transmittance_s,
            self.multiscatter_s,
            self.cloud_field_s,
            self.view_s,
            self.aerial_s,
            self.prefilter_s,
        ] {
            rhi.retire_sampled_image(slot, retire_timeline);
        }
        for slot in [
            self.transmittance_u,
            self.multiscatter_u,
            self.cloud_field_u,
            self.view_u,
            self.aerial_u,
            self.prefilter_u,
        ] {
            rhi.retire_storage_image(slot, retire_timeline);
        }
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
        let mut bind = |img: &RenderImage, s: u32, u: u32, name: &'static str| {
            let id = rdg.register_image(img.as_rdg_resource(s, u), ro);
            rdg.name_image(id, name);
            id
        };
        let transmittance = bind(
            &state.transmittance,
            state.transmittance_s,
            state.transmittance_u,
            "sky_transmittance",
        );
        let multiscatter = bind(
            &state.multiscatter,
            state.multiscatter_s,
            state.multiscatter_u,
            "sky_multiscatter",
        );
        let cloud_field = bind(
            &state.cloud_field,
            state.cloud_field_s,
            state.cloud_field_u,
            "cloud_field",
        );
        let view = bind(&state.view, state.view_s, state.view_u, "sky_view");
        let aerial = bind(&state.aerial, state.aerial_s, state.aerial_u, "sky_aerial");
        let prefilter = bind(
            &state.prefilter,
            state.prefilter_s,
            state.prefilter_u,
            "sky_prefilter",
        );
        let sky_sh_id = rdg.track_buffer(state.sky_sh_buf.handle);
        rdg.name_buffer(state.sky_sh_buf.handle, "sky_sh_buf");
        let res = SkyResources {
            transmittance,
            multiscatter,
            cloud_field,
            view,
            aerial,
            prefilter,
            sky_sh_id,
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
    pub buffer: RenderBuffer,
}

impl ExposureState {
    pub fn get(scene: &GpuSceneCache) -> Result<Arc<Self>> {
        scene.viewport.features.get_or_init(|| {
            let buffer = scene.create_buffer(
                MemoryClass::Scene,
                "AutoExposureHistogram64_272B",
                272,
                BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
                MemoryLocation::GpuOnly,
            )?;
            scene.immediate_submit(|enc| {
                enc.fill_buffer(buffer.handle, 0, WHOLE_SIZE, 0);
            })?;
            Ok(Self { buffer })
        })
    }
}
