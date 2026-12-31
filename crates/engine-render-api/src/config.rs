//! View options and feature negotiation. No per-frame resource handles.
use crate::{
    CameraExposure, GpuAtmosphereParams, GpuStylizedParams, PageBudgets, RdgDebugConfig,
    ReconstructionMode, ReconstructionRequest,
};
use anyhow::{Result, ensure};
use engine_assets::GpuWorldSurfaceParams;
use std::hash::{Hash, Hasher};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DenoiseMode {
    Off = 0,
    #[default]
    RelaxAtrous = 1,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ShadowMode {
    #[default]
    Auto,
    Mega,
    Vsm,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum RayWind {
    #[default]
    Near,
    Static,
}
/// Hardware ray-tracing acceleration backend selection.
///
/// `Auto` (default) inspects Vulkan device capabilities directly:
/// NV PTLAS + CLAS -> NV CLAS + KHR TLAS -> vendor-agnostic KHR BLAS + TLAS.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum RayAccelBackend {
    #[default]
    Auto,
    /// NV CLAS + shared KHR TLAS refit (disables PTLAS on PTLAS-capable hardware).
    KhrTlas,
    /// Vendor-agnostic `VK_KHR_acceleration_structure` BLAS + TLAS (disables NV CLAS & PTLAS).
    StandardKhr,
}

impl std::str::FromStr for RayAccelBackend {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "khr-tlas" => Ok(Self::KhrTlas),
            "khr" => Ok(Self::StandardKhr),
            _ => anyhow::bail!("unknown ray backend {value:?}, expected auto, khr-tlas or khr"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum SecondaryRays {
    /// Reflections try the screen first, then hardware when available.
    /// Other secondary rays prefer hardware on supported devices.
    #[default]
    Auto,
    /// Require hardware for off-screen surfaces. Allow screen-first traces.
    Mega,
    /// Require hardware intersections. A confirmed hit may still read
    /// screen lighting after depth, material and face validation.
    Hardware,
    Screen,
}
impl SecondaryRays {
    /// Screen pretrace for GI, transmission and local visibility. Hybrid reflections
    /// use the visible surface buffer directly and have their own pretrace policy.
    pub fn screen_first(self, hardware: bool) -> bool {
        match self {
            Self::Auto => !hardware,
            Self::Mega | Self::Screen => true,
            Self::Hardware => false,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum LocalShadows {
    #[default]
    Auto,
    Mega,
    Contact,
    Off,
}
#[derive(Default, Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RayDemand {
    pub primary: bool,
    pub local: bool,
    pub surface: bool,
}
impl RayDemand {
    pub fn any(self) -> bool {
        self.primary || self.local || self.surface
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum DirectMode {
    #[default]
    Mega,
    MegaFull,
    Clustered,
}
impl DirectMode {
    pub fn sampled(self) -> bool {
        self != Self::Clustered
    }
    pub fn sample_stride(self) -> u32 {
        if self == Self::Mega { 2 } else { 1 }
    }
}
/// Per-receiver budget for stochastic lights. Sample rate and pixel stride
/// are independent. The exhaustive path ignores this setting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[repr(u32)]
pub enum LightSamples {
    One = 1,
    Two = 2,
    #[default]
    Four = 4,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum IndirectMode {
    #[default]
    Gi12,
    /// Hardware-traced world-space irradiance with per-probe visibility.
    Irradiance,
    Ibl,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum RadianceMode {
    /// World surfaces and, on hardware ray queries, distant directional samples.
    #[default]
    Auto,
    /// Keep the surface cache only.
    World,
    /// Only the directional volume. Light its hits without surface records.
    Directional,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ReflectionCache {
    /// Read published caches without extending their lifetime.
    #[default]
    Shared,
    /// Request caches even if no other consumer needs them.
    Request,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
/// The reflection and transmission passes choose their own source.
pub enum SurfaceMode {
    #[default]
    Hybrid,
    Screen,
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum CloudMode {
    Scene,
    #[default]
    Clear,
    Overcast,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum ParticleMode {
    Fireflies,
    Snow,
    #[default]
    Off,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum PcgMode {
    Scatter,
    Grid,
    #[default]
    Off,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RenderOptions {
    pub exposure: CameraExposure,
    pub shadow: ShadowMode,
    pub rays: SecondaryRays,
    pub ray_wind: RayWind,
    /// Chosen when the GPU scene is created. Switch backends by reloading the scene.
    pub ray_backend: RayAccelBackend,
    pub local_shadows: LocalShadows,
    pub direct: DirectMode,
    pub light_samples: LightSamples,
    pub reflection_resampling: bool,
    pub reconstruction: ReconstructionRequest,
    pub indirect: IndirectMode,
    pub reflections: SurfaceMode,
    pub transmission: SurfaceMode,
    pub clouds: CloudMode,
    pub radiance_cache: RadianceMode,
    pub reflection_cache: ReflectionCache,
    pub denoise: DenoiseMode,
    pub particles: ParticleMode,
    pub pcg: PcgMode,
}

impl RenderOptions {
    /// Exhaustively hash all pass-topology-affecting options so adding any new
    /// field to `RenderOptions` forces updating the transient-pool cache key.
    pub fn hash_topology<H: Hasher>(&self, h: &mut H) {
        let Self {
            exposure,
            shadow,
            rays,
            ray_wind: _,
            ray_backend: _,
            local_shadows,
            direct,
            light_samples: _,
            reflection_resampling,
            reconstruction,
            indirect,
            reflections,
            transmission,
            clouds,
            radiance_cache,
            reflection_cache,
            denoise,
            particles,
            pcg,
        } = self;
        exposure.automatic().hash(h);
        shadow.hash(h);
        rays.hash(h);
        local_shadows.hash(h);
        direct.hash(h);
        reflection_resampling.hash(h);
        reconstruction.hash(h);
        indirect.hash(h);
        reflections.hash(h);
        transmission.hash(h);
        clouds.hash(h);
        radiance_cache.hash(h);
        reflection_cache.hash(h);
        denoise.hash(h);
        particles.hash(h);
        pcg.hash(h);
    }
}
/// Runtime controls for testing culling and routing on the same scene and device.
/// Zero thresholds route that primitive type through the hardware path.
#[derive(Clone, Copy, Debug)]
pub struct GeometryTuning {
    pub instance_hierarchy: bool,
    pub instance_hiz: bool,
    pub node_hiz: bool,
    pub cluster_hiz: bool,
    /// Conservative pixel-center rejection, independent of Hi-Z history.
    pub cluster_samples: bool,
    /// Number of workgroups targeted before switching from two levels to one.
    pub expansion_groups: u32,
    /// Upper bound. Dense and sparse clusters compete by projected work within it.
    pub software_triangle_px: f32,
    pub software_brick_px: f32,
    /// Additional instrumentation in separate shader variants.
    pub raster_audit: bool,
}
impl Default for GeometryTuning {
    fn default() -> Self {
        Self {
            instance_hierarchy: true,
            instance_hiz: true,
            node_hiz: true,
            cluster_hiz: true,
            cluster_samples: true,
            expansion_groups: 96,
            software_triangle_px: Self::MAX_TRIANGLE_PX,
            software_brick_px: Self::MAX_BRICK_PX,
            raster_audit: false,
        }
    }
}
// Pixel-center edge equations in cluster_soft_rast use signed 24.8
// coordinates. Include one extra pixel for rounding and the last step.
const _: () = {
    let extent = (GeometryTuning::MAX_TRIANGLE_PX as i64 + 1) * 256;
    assert!(2 * extent * extent <= i32::MAX as i64);
};

impl GeometryTuning {
    pub const MAX_EXPANSION_GROUPS: u32 = crate::layout::DAG_ROW_GROUPS;
    // The work estimate also limits long slivers. Allow dense 128-face
    // clusters to use compute past the old, smaller meshlet footprint.
    pub const MAX_TRIANGLE_PX: f32 = 64.;
    pub const MAX_BRICK_PX: f32 = 14.;

    pub fn bits(self) -> u32 {
        use crate::layout::culling::*;
        (u32::from(self.instance_hierarchy) * HIERARCHY)
            | (u32::from(self.instance_hiz) * INSTANCE_HIZ)
            | (u32::from(self.node_hiz) * NODE_HIZ)
            | (u32::from(self.cluster_hiz) * CLUSTER_HIZ)
            | (u32::from(self.cluster_samples) * CLUSTER_SAMPLES)
    }

    /// Hash geometry pass-topology toggles that add or remove RDG passes (e.g.
    /// two-pass Hi-Z recovery or software rasterizer paths) so transient buffer
    /// pools repack cleanly when `GeometryTuning` changes at runtime.
    pub fn hash_topology<H: Hasher>(&self, h: &mut H) {
        let Self {
            instance_hierarchy,
            instance_hiz,
            node_hiz,
            cluster_hiz,
            cluster_samples: _,
            expansion_groups,
            software_triangle_px,
            software_brick_px,
            raster_audit: _,
        } = *self;
        instance_hierarchy.hash(h);
        instance_hiz.hash(h);
        node_hiz.hash(h);
        cluster_hiz.hash(h);
        (expansion_groups > 0).hash(h);
        (software_triangle_px > 0.).hash(h);
        (software_brick_px > 0.).hash(h);
    }
}
#[derive(Clone, Copy, Debug)]
pub struct RenderConfig {
    pub geometry: GeometryTuning,
    pub options: RenderOptions,
    pub rdg: RdgDebugConfig,
    pub enable_shadows: bool,
    /// Build diagnostic nodes, edges and queue assignments only for selected frames.
    pub capture_graph: bool,
    /// Include transient allocation names and lifetimes without forcing synchronous graph capture.
    pub capture_timeline: bool,
    /// Include raw visibility words in synchronous frame readback for culling audits.
    pub capture_visibility: bool,
    /// Optional diagnostic threshold on live device-local bytes. Zero disables it.
    pub gpu_memory_budget_bytes: u64,
    pub page_budgets: PageBudgets,
    pub enable_taa: bool,
    pub taa_blend: f32,
    /// Optional Look-Dev debug visualization mode toggled from Studio UI.
    pub debug_view: engine_telemetry::DebugViewId,
    /// Scene-authored generic Atmosphere & Cloud parameter collection.
    pub atmosphere: GpuAtmosphereParams,
    /// Scene-authored generic World Surface Parameter Collection (triplanar terrain layers,
    /// top-coat deposition, and global wetness).
    pub world_surface: GpuWorldSurfaceParams,
    /// Scene-authored Stylized Rendering, Saturated Penumbra Post-Process & Ramp Sky params.
    pub stylized: GpuStylizedParams,
}

impl RenderConfig {
    /// A joint provider replaces the per-pixel direct, shadow, reflection
    /// and final image denoisers. Probe integration remains independent.
    pub fn denoiser(&self) -> DenoiseMode {
        if self.options.reconstruction.mode == ReconstructionMode::RayReconstruction {
            DenoiseMode::Off
        } else {
            self.options.denoise
        }
    }
    /// Even a full light list samples points on finite area emitters.
    pub fn filter_direct_samples(&self) -> bool {
        if self.options.direct.sampled() {
            // Integrated MegaLights reconstruction is part of sampled shading.
            self.options.reconstruction.mode != ReconstructionMode::RayReconstruction
        } else {
            self.denoiser() != DenoiseMode::Off && self.local_shadows_enabled()
        }
    }
    pub fn shadows_enabled(&self) -> bool {
        self.enable_shadows && self.options.shadow != ShadowMode::Off
    }
    pub fn local_shadows_enabled(&self) -> bool {
        self.shadows_enabled() && self.options.local_shadows != LocalShadows::Off
    }
    pub fn ray_demand(&self, supported: bool, requested: RayDemand) -> Result<RayDemand> {
        ensure!(
            self.options.indirect != IndirectMode::Irradiance
                || (supported && self.options.rays != SecondaryRays::Screen),
            "irradiance field GI needs hardware surface queries (use --gi gi12 for screen rays)"
        );
        let primary = self.use_ray_scene(supported, requested.primary)?;
        let local = requested.local
            && self.local_shadows_enabled()
            && match self.options.local_shadows {
                LocalShadows::Auto => {
                    supported
                        && !matches!(self.options.shadow, ShadowMode::Vsm)
                        && self.page_budgets.shadow_job_limit == u32::MAX
                }
                LocalShadows::Mega => true,
                LocalShadows::Contact | LocalShadows::Off => false,
            };
        let surface = requested.surface
            && match self.options.rays {
                SecondaryRays::Auto => supported,
                SecondaryRays::Mega | SecondaryRays::Hardware => true,
                SecondaryRays::Screen => false,
            };
        ensure!(
            supported || !(local || surface),
            "requested hardware ray visibility or surface queries require VK_KHR_ray_query support"
        );
        Ok(RayDemand {
            primary,
            local,
            surface,
        })
    }
    pub fn use_ray_scene(&self, supported: bool, requested: bool) -> Result<bool> {
        if !self.shadows_enabled() || !requested {
            return Ok(false);
        }
        match self.options.shadow {
            ShadowMode::Auto => Ok(supported && self.page_budgets.shadow_job_limit == u32::MAX),
            ShadowMode::Vsm | ShadowMode::Off => Ok(false),
            ShadowMode::Mega => {
                ensure!(
                    supported,
                    "ray-traced primary shadows require VK_KHR_ray_query support"
                );
                Ok(true)
            }
        }
    }
}
impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            enable_shadows: true,
            geometry: Default::default(),
            capture_graph: false,
            capture_timeline: false,
            capture_visibility: false,
            options: Default::default(),
            rdg: Default::default(),
            gpu_memory_budget_bytes: 0,
            page_budgets: PageBudgets::default(),
            enable_taa: true,
            taa_blend: 0.16,
            debug_view: engine_telemetry::DebugViewId::LIT,
            atmosphere: GpuAtmosphereParams::default(),
            world_surface: GpuWorldSurfaceParams::default(),
            stylized: GpuStylizedParams::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampled_direct_history_follows_shadow_and_denoiser_ownership() {
        let mut config = RenderConfig::default();
        config.options.direct = DirectMode::Clustered;
        config.options.local_shadows = LocalShadows::Off;
        assert!(!config.filter_direct_samples());
        config.options.local_shadows = LocalShadows::Contact;
        assert!(config.filter_direct_samples());
        config.enable_shadows = false;
        assert!(!config.filter_direct_samples());
        config.options.direct = DirectMode::Mega;
        assert!(config.filter_direct_samples());
        config.options.denoise = DenoiseMode::Off;
        assert!(config.filter_direct_samples());
        config.options.denoise = DenoiseMode::RelaxAtrous;
        config.options.reconstruction.mode = ReconstructionMode::RayReconstruction;
        assert!(!config.filter_direct_samples());
    }

    #[test]
    fn ray_demand_irradiance_and_ray_scene_routing() -> Result<()> {
        let mut c = RenderConfig::default();
        let all = RayDemand {
            primary: true,
            local: true,
            surface: true,
        };
        c.options.shadow = ShadowMode::Vsm;
        assert_eq!(
            c.ray_demand(true, all)?,
            RayDemand {
                primary: false,
                local: false,
                surface: true
            }
        );
        c.options.local_shadows = LocalShadows::Mega;
        assert_eq!(
            c.ray_demand(true, all)?,
            RayDemand {
                primary: false,
                local: true,
                surface: true
            }
        );
        assert!(c.ray_demand(false, all).is_err());
        c.enable_shadows = false;
        assert!(c.ray_demand(true, all)?.surface);
        c.options.rays = SecondaryRays::Screen;
        assert!(!c.ray_demand(true, all)?.any());
        for backend in [SecondaryRays::Mega, SecondaryRays::Hardware] {
            c.options.rays = backend;
            assert!(!c.ray_demand(false, RayDemand::default())?.any());
            assert!(c.ray_demand(false, all).is_err());
            assert!(c.ray_demand(true, all)?.surface);
        }

        let mut config = RenderConfig::default();
        config.options.indirect = IndirectMode::Irradiance;
        let surface = RayDemand {
            surface: true,
            ..RayDemand::default()
        };
        assert!(config.ray_demand(true, surface)?.surface);
        assert!(config.ray_demand(false, surface).is_err());
        config.options.rays = SecondaryRays::Screen;
        assert!(config.ray_demand(true, surface).is_err());
        config.options.indirect = IndirectMode::Gi12;
        assert!(!config.ray_demand(true, surface)?.surface);

        let mut config = RenderConfig::default();
        assert!(config.use_ray_scene(true, true)?);
        assert!(!config.use_ray_scene(false, true)?);
        assert!(!config.use_ray_scene(true, false)?);
        config.page_budgets.shadow_job_limit = 8;
        assert!(!config.use_ray_scene(true, true)?);
        config.options.shadow = ShadowMode::Mega;
        assert!(config.use_ray_scene(false, true).is_err());
        config.enable_shadows = false;
        assert!(!config.use_ray_scene(true, true)?);
        Ok(())
    }
}
