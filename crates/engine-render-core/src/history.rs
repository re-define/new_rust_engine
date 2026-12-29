//! A camera discontinuity and a change of estimator have different lifetimes.
//! Compare effective inputs after resource negotiation. Histories additionally
//! check the submitted frame, jitter and receiver on the GPU.
use crate::config::RayDemand;
use crate::layout::draw_flags::*;
use crate::{
    CameraSnapshot, DemandSet, RayWind, RenderConfig, RenderOptions, SecondaryRays, SurfaceMode,
    demand,
};
use engine_core::time::FrameTime;
use glam::{DVec3, Vec3};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistorySignal {
    Shadow,
    Direct,
    Indirect,
    Reflection,
}

#[derive(Default)]
pub(crate) struct ViewHistory {
    last: Option<View>,
    reuse: Reuse,
}

#[derive(Default, Clone, Copy)]
struct Reuse {
    shadow: bool,
    direct: bool,
    indirect: bool,
    reflection: bool,
}

pub(crate) struct PreviousView {
    pub eye: Vec3,
    pub jitter: [f32; 2],
    pub flags: u32,
}

struct View {
    frame: u64,
    position: DVec3,
    forward: Vec3,
    jitter: [f32; 2],
    projection: [u32; 5],
    inputs: Inputs,
}

#[derive(Clone, Copy)]
pub(crate) struct Inputs {
    options: RenderOptions,
    rays: RayDemand,
    caches: [bool; 2],
    flags: u32,
    taa: bool,
    graded_history: bool,
    surface: u32,
    atmosphere: u32,
}

impl Inputs {
    pub fn new(
        config: &RenderConfig,
        rays: RayDemand,
        demands: &DemandSet,
        surface: u32,
        atmosphere: u32,
    ) -> Self {
        let options = config.options;
        let hardware = rays.surface && !options.rays.screen_first(rays.surface);
        let mut flags = 0;
        if config.shadows_enabled() {
            flags |= CAMERA_FLAG_SUN_SHADOW;
        }
        if config.local_shadows_enabled() {
            flags |= CAMERA_FLAG_LOCAL_SHADOW;
        }
        if hardware {
            flags |= CAMERA_FLAG_HARDWARE_TRACE;
        }
        if rays.surface
            && options.reflections == SurfaceMode::Hybrid
            && options.rays != SecondaryRays::Hardware
        {
            flags |= CAMERA_FLAG_REFLECTION_SSR;
        }
        if rays.surface && options.ray_wind == RayWind::Static {
            flags |= CAMERA_FLAG_STATIC_RAYS;
        }
        Self {
            options,
            rays,
            flags,
            surface,
            atmosphere,
            taa: config.enable_taa,
            graded_history: config.enable_taa
                && options.reconstruction.mode == engine_render_api::ReconstructionMode::Native
                && config.stylized.penumbra_enabled(),
            caches: [
                demands.contains::<demand::WorldRadianceCacheDemand>(),
                demands.contains::<demand::DirectionalRadianceCacheDemand>() && rays.surface,
            ],
        }
    }

    // A quality change which only alters the proposal, number of trials, or
    // display exposure does not change the target scene-linear radiance.
    fn compare(self, old: Self) -> (Reuse, u32) {
        let a = self.options;
        let b = old.options;
        let changed = self.flags ^ old.flags;
        let geometry = self.surface == old.surface;
        let wind = a.ray_wind == b.ray_wind;
        let sky = self.atmosphere == old.atmosphere && a.clouds == b.clouds;
        let shadow = geometry
            && self.rays.primary == old.rays.primary
            && changed & CAMERA_FLAG_SUN_SHADOW == 0
            && (!self.rays.primary || wind);
        let direct = geometry
            && a.direct == b.direct
            && self.rays.local == old.rays.local
            && changed & CAMERA_FLAG_LOCAL_SHADOW == 0
            && (!self.rays.local
                || (wind && a.rays.screen_first(true) == b.rays.screen_first(true)));
        // Screen probes and specular paths share hit shading, not their
        // directional and pixel histories. Use active cache layers, not requests.
        let incident = geometry
            && sky
            && changed & !CAMERA_FLAG_REFLECTION_SSR == 0
            && self.rays.surface == old.rays.surface;
        let indirect = incident && a.indirect == b.indirect && self.caches == old.caches;
        let reflection = incident
            && changed & CAMERA_FLAG_REFLECTION_SSR == 0
            && a.reflections == b.reflections
            && self.reflection_caches() == old.reflection_caches();
        let display = shadow
            && direct
            && indirect
            && reflection
            && self.taa == old.taa
            && self.graded_history == old.graded_history
            && a.reconstruction == b.reconstruction
            && a.transmission == b.transmission
            && a.denoise == b.denoise
            && a.particles == b.particles
            && a.pcg == b.pcg;
        let mut flags = 0;
        if !display {
            flags |= CAMERA_FLAG_RESET_DISPLAY;
        }
        if !sky {
            flags |= CAMERA_FLAG_RESET_SKY;
        }
        (
            Reuse {
                shadow,
                direct,
                indirect,
                reflection,
            },
            flags,
        )
    }

    fn reflection_caches(self) -> [bool; 2] {
        if self.options.reflection_cache == crate::ReflectionCache::Off {
            [false; 2]
        } else {
            self.caches
        }
    }
}

impl ViewHistory {
    pub fn accepts(&self, signal: HistorySignal) -> bool {
        match signal {
            HistorySignal::Shadow => self.reuse.shadow,
            HistorySignal::Direct => self.reuse.direct,
            HistorySignal::Indirect => self.reuse.indirect,
            HistorySignal::Reflection => self.reuse.reflection,
        }
    }

    pub fn advance(
        &mut self,
        cam: &CameraSnapshot,
        time: FrameTime,
        inputs: Inputs,
    ) -> PreviousView {
        let view = View {
            frame: time.frame_id,
            position: cam.world_pos,
            forward: (cam.target - cam.world_pos).as_vec3().normalize_or_zero(),
            jitter: cam.jitter_ndc,
            projection: [
                cam.width,
                cam.height,
                cam.fov_y_rad.to_bits(),
                cam.aspect.to_bits(),
                cam.near.to_bits(),
            ],
            inputs,
        };
        let last = self.last.as_ref();
        // A fast but continuous view can still overlap several world
        // clipmaps. Only an explicit discontinuity or skipped submission
        // invalidates their time line. The GPU also verifies world and light keys.
        let reset_probes =
            time.resets_history() || last.is_none_or(|p| view.frame != p.frame.wrapping_add(1));
        let cut = reset_probes
            || last.is_some_and(|p| {
                view.forward.dot(p.forward) < 0.7
                    || (view.position - p.position).length_squared() > 25. * 25.
            });
        let mut flags = inputs.flags;
        if reset_probes {
            flags |= CAMERA_FLAG_RESET_PROBES;
        }
        if cut {
            flags |= CAMERA_FLAG_CAMERA_CUT;
        }
        let (eye, jitter) = if let Some(p) =
            last.filter(|p| !cut && p.projection == view.projection)
        {
            let (reuse, reset) = inputs.compare(p.inputs);
            self.reuse = reuse;
            flags |= reset;
            ((p.position - view.position).as_vec3(), p.jitter)
        } else {
            self.reuse = Reuse::default();
            flags |= CAMERA_FLAG_RESET_HISTORY | CAMERA_FLAG_RESET_DISPLAY | CAMERA_FLAG_RESET_SKY;
            (Vec3::ZERO, view.jitter)
        };
        self.last = Some(view);
        PreviousView { eye, jitter, flags }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DirectMode, LightSamples, ReflectionCache};

    fn active() -> Inputs {
        active_with(RenderConfig::default())
    }

    fn active_with(config: RenderConfig) -> Inputs {
        let mut demands = DemandSet::new();
        demands.insert::<demand::WorldRadianceCacheDemand>();
        demands.insert::<demand::DirectionalRadianceCacheDemand>();
        Inputs::new(
            &config,
            RayDemand {
                primary: true,
                local: true,
                surface: true,
            },
            &demands,
            15,
            7,
        )
    }

    #[test]
    fn strict_hardware_disables_only_the_automatic_reflection_pretrace() {
        let auto = active();
        let mut config = RenderConfig::default();
        config.options.rays = SecondaryRays::Hardware;
        let strict = active_with(config);
        assert_ne!(auto.flags & CAMERA_FLAG_HARDWARE_TRACE, 0);
        assert_ne!(auto.flags & CAMERA_FLAG_REFLECTION_SSR, 0);
        assert_eq!(auto.flags ^ strict.flags, CAMERA_FLAG_REFLECTION_SSR);
        let (reuse, reset) = strict.compare(auto);
        assert!(reuse.shadow && reuse.direct && reuse.indirect && !reuse.reflection);
        assert_eq!(reset, CAMERA_FLAG_RESET_DISPLAY);
    }

    #[test]
    fn change_proposals_without_changing_scene_radiance() {
        let a = active();
        let mut b = a;
        b.options.light_samples = LightSamples::One;
        b.options.exposure = crate::CameraExposure::Fixed { gain_ev: -1. };
        let (reuse, reset) = b.compare(a);
        assert!(reuse.shadow && reuse.direct && reuse.indirect && reuse.reflection);
        assert_eq!(reset, 0);
    }

    #[test]
    fn changing_one_provider_does_not_discard_other_signals() {
        let a = active();
        let mut b = a;
        b.options.reflection_cache = ReflectionCache::Off;
        let (r, flags) = b.compare(a);
        assert!(r.shadow && r.direct && r.indirect && !r.reflection);
        assert_eq!(flags, CAMERA_FLAG_RESET_DISPLAY);
        b = a;
        b.options.direct = DirectMode::Clustered;
        let (r, flags) = b.compare(a);
        assert!(r.shadow && !r.direct && r.indirect && r.reflection);
        assert_eq!(flags, CAMERA_FLAG_RESET_DISPLAY);
        b = a;
        b.graded_history = !a.graded_history;
        let (r, flags) = b.compare(a);
        assert!(r.shadow && r.direct && r.indirect && r.reflection);
        assert_eq!(flags, CAMERA_FLAG_RESET_DISPLAY);
        b = a;
        b.options.transmission = SurfaceMode::Off;
        let (r, flags) = b.compare(a);
        assert!(r.shadow && r.direct && r.indirect && r.reflection);
        assert_eq!(flags, CAMERA_FLAG_RESET_DISPLAY);
        b = a;
        b.flags ^= CAMERA_FLAG_HARDWARE_TRACE;
        let (r, flags) = b.compare(a);
        assert!(r.shadow && r.direct && !r.indirect && !r.reflection);
        assert_eq!(flags, CAMERA_FLAG_RESET_DISPLAY);
        b = a;
        b.surface += 1;
        let (r, flags) = b.compare(a);
        assert!(!r.shadow && !r.direct && !r.indirect && !r.reflection);
        assert_eq!(flags, CAMERA_FLAG_RESET_DISPLAY);
    }

    #[test]
    fn advance_flags_cold_frame_and_teleport_cuts_without_false_positives() {
        use engine_core::time::{EngineClock, FrameInput};
        use glam::{DVec3, Vec3};

        let mut clock = EngineClock::default();
        let t0 = clock.advance(FrameInput::WARMUP);
        let t1 = clock.advance(FrameInput::WARMUP);
        let t2 = clock.advance(FrameInput::WARMUP);
        let inputs = active();
        let mut hist = ViewHistory::default();
        let mut cam = CameraSnapshot {
            world_pos: DVec3::new(0.0, 2.0, 0.0),
            target: DVec3::new(0.0, 2.0, -10.0),
            fov_y_rad: std::f32::consts::FRAC_PI_3,
            near: 0.1,
            aspect: 16.0 / 9.0,
            width: 1280,
            height: 720,
            hour_of_day: 12.0,
            sun_toward_sky: Vec3::Y,
            moon_toward_sky: Vec3::NEG_Y,
            wind_strength: 0.0,
            exposure_ev: 0.0,
            jitter_ndc: [0.0, 0.0],
        };

        assert_ne!(
            hist.advance(&cam, t0, inputs).flags & CAMERA_FLAG_CAMERA_CUT,
            0
        );
        assert_eq!(
            hist.advance(&cam, t1, inputs).flags & CAMERA_FLAG_CAMERA_CUT,
            0
        );
        cam.world_pos = DVec3::new(-500.0, 10.0, 800.0);
        assert_ne!(
            hist.advance(&cam, t2, inputs).flags & CAMERA_FLAG_CAMERA_CUT,
            0
        );
    }
}
