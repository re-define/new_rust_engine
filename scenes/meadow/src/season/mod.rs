//! Central UE5-style `SeasonController`, interactive `GroundTrailField` (grass flattening +
//! winter snow footprints), Niagara seasonal weather VFX, and UAF runner behavior.

pub(super) mod palette;
mod trail;
mod weather_vfx;

use crate::{lerp3, terrain::terrain_height};
use engine_render_api::{GpuRvtStamp, GpuStylizedParams, RvtVolumeId, RvtWorld};
use engine_sim::authoring::{
    DataLayerId, DataLayerState, EntityId, GpuWorldSurfaceParams, VfxBurstEvent, VfxSystemId,
    VfxWorld, World, smoothstep_range as smoothstep,
};
use glam::{DVec3, Quat, Vec2, Vec3};
use std::sync::{Arc, OnceLock};
use trail::{GroundTrailField, TrailEvents};

pub use trail::MeadowRunnerBehavior;
pub(crate) use trail::meadow_footpath_stamps;
pub use weather_vfx::{
    autumn_leaves_vfx, summer_pollen_vfx, winter_footstep_puff_vfx, winter_snowfall_vfx,
};

pub const SEASON_CYCLE_SECONDS: f64 = 18.0;
pub const MEADOW_GRASS_LAYER: DataLayerId = DataLayerId(1);

#[inline]
pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

#[inline]
fn season_lerp(summer: f32, autumn: f32, winter: f32, autumn_w: f32, winter_w: f32) -> f32 {
    lerp(lerp(summer, autumn, autumn_w), winter, winter_w)
}

#[inline]
fn season_lerp3(
    summer: [f32; 3],
    autumn: [f32; 3],
    winter: [f32; 3],
    autumn_w: f32,
    winter_w: f32,
) -> [f32; 3] {
    lerp3(lerp3(summer, autumn, autumn_w), winter, winter_w)
}

pub(crate) fn stylized_params(t: f32, autumn_w: f32, winter_w: f32) -> GpuStylizedParams {
    let zenith = season_lerp3(
        [0.14, 0.58, 2.15],
        [0.10, 0.38, 1.65],
        [0.05, 0.16, 1.48],
        autumn_w,
        winter_w,
    );
    let horizon = season_lerp3(
        [1.45, 2.25, 2.75],
        [1.65, 1.78, 1.72],
        [1.55, 1.85, 2.38],
        autumn_w,
        winter_w,
    );
    let cloud_cov = season_lerp(0.72, 0.42, 0.34, autumn_w, winter_w);
    let cloud_puff = season_lerp(1.24, 0.74, 0.62, autumn_w, winter_w);
    let cloud_lit = season_lerp3(
        [4.20, 4.10, 3.85],
        [3.85, 3.05, 2.25],
        [2.95, 3.15, 3.65],
        autumn_w,
        winter_w,
    );
    let cloud_shd = season_lerp3(
        [0.72, 1.18, 2.15],
        [0.68, 0.85, 1.48],
        [0.36, 0.58, 1.48],
        autumn_w,
        winter_w,
    );
    let pen_color = season_lerp3(
        [0.78, 1.24, 0.64],
        [1.38, 0.78, 0.38],
        [0.58, 0.74, 1.48],
        autumn_w,
        winter_w,
    );
    let shd_tint = season_lerp3(
        [0.52, 0.76, 1.32],
        [0.56, 0.68, 1.24],
        [0.38, 0.58, 1.52],
        autumn_w,
        winter_w,
    );
    let pen_strength = season_lerp(1.55, 1.75, 1.80, autumn_w, winter_w);

    GpuStylizedParams {
        penumbra_params: [pen_strength, 0.34, 0.25, 0.60],
        penumbra_color_range: [pen_color[0], pen_color[1], pen_color[2], 1.15],
        shadow_tint_sky: [shd_tint[0], shd_tint[1], shd_tint[2], 1.0],
        sky_zenith_cloud: [zenith[0], zenith[1], zenith[2], cloud_cov],
        sky_horizon_haze: [
            horizon[0],
            horizon[1],
            horizon[2],
            lerp(0.76, 0.88, winter_w),
        ],
        cloud_lit_params: [cloud_lit[0], cloud_lit[1], cloud_lit[2], cloud_puff],
        cloud_shadow_drift: [cloud_shd[0], cloud_shd[1], cloud_shd[2], t * 0.012],
    }
}

/// Shared simulation clock aligning UAF runner choreography with `SeasonController` & camera track.
pub struct MeadowClock {
    start_s: OnceLock<f64>,
}

impl MeadowClock {
    pub fn new() -> Self {
        Self {
            start_s: OnceLock::new(),
        }
    }

    pub fn cycle_time(&self, game_s: f64) -> f64 {
        let t0 = *self.start_s.get_or_init(|| game_s);
        let elapsed = (game_s - t0).max(0.0);
        if (SEASON_CYCLE_SECONDS - 0.001..=SEASON_CYCLE_SECONDS + 0.05).contains(&elapsed) {
            SEASON_CYCLE_SECONDS - 0.001
        } else {
            elapsed % SEASON_CYCLE_SECONDS
        }
    }
}

/// Wind-animated garment on the clothesline.
#[derive(Clone, Copy)]
pub struct HangingGarment {
    pub entity: EntityId,
    pub base_pos: DVec3,
    pub base_rot: Quat,
    pub phase: f32,
}

/// Visibility-togglable seasonal entity (leaf stage, wildflower, snowman, backpack).
#[derive(Clone, Copy)]
pub struct SeasonalProp {
    pub entity: EntityId,
    pub base_pos: DVec3,
    pub base_rot: Quat,
    pub base_scale: Vec3,
}

pub(crate) struct SeasonControllerDesc {
    pub clock: Arc<MeadowClock>,
    pub rvt_vol: RvtVolumeId,
    pub runner_entity: EntityId,
    pub canopy_stages: [SeasonalProp; 3],
    pub bush_stage0: Vec<SeasonalProp>,
    pub bush_stage1: Vec<SeasonalProp>,
    pub wildflowers: Vec<SeasonalProp>,
    pub garments: Vec<HangingGarment>,
    pub winter_props: Vec<SeasonalProp>,
    pub vfx_pollen: VfxSystemId,
    pub vfx_leaves: VfxSystemId,
    pub vfx_snow: VfxSystemId,
    pub vfx_step_puff: VfxSystemId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveStampMode {
    GrassTrample,
    SnowFootprint,
}

pub(crate) struct SeasonController {
    scene: SeasonControllerDesc,
    /// Authored initial scales for canopy stages, wildflowers and winter props.
    group_scales: [f32; 5],
    trail: GroundTrailField,
    active_stamp_mode: Option<ActiveStampMode>,
    last_time: f32,
    vfx_accum: f32,
}

impl SeasonController {
    pub(crate) fn new(desc: SeasonControllerDesc, world: &mut World) -> Self {
        desc.tint_leaves(world, 0.);
        Self {
            scene: desc,
            group_scales: [1.0, 1.0, 1.0, 1.0, 0.0],
            trail: GroundTrailField::default(),
            active_stamp_mode: None,
            last_time: -1.0,
            vfx_accum: 0.0,
        }
    }

    pub fn tick(&mut self, world: &mut World, game_s: f64, dt: f32) {
        let t = self.scene.clock.cycle_time(game_s) as f32;
        if self.last_time > t + 1.0 {
            self.trail.clear();
            if self.active_stamp_mode.is_some() {
                self.clear_dynamic_stamps(world);
            }
        }
        self.last_time = t;

        let autumn_w = smoothstep(5.4, 6.8, t);
        let winter_w = smoothstep(11.2, 12.6, t);

        self.update_environment_resources(world, t, autumn_w, winter_w);
        self.update_seasonal_props(world, t, winter_w);
        let snow_step_pos = self.update_runner_and_trails(world, winter_w);
        self.emit_weather_vfx(world, dt, autumn_w, winter_w, snow_step_pos);
    }

    fn clear_dynamic_stamps(&mut self, world: &mut World) {
        if let Some(rvt) = world.resource_mut::<RvtWorld>() {
            rvt.clear_dynamic_stamps(self.scene.rvt_vol);
        }
        self.active_stamp_mode = None;
    }

    fn update_environment_resources(
        &mut self,
        world: &mut World,
        t: f32,
        autumn_w: f32,
        winter_w: f32,
    ) {
        let stylized = stylized_params(t, autumn_w, winter_w);
        if let Some(res) = world.resource_mut::<GpuStylizedParams>() {
            *res = stylized;
        } else {
            world.insert_resource(stylized);
        }

        let surface = world
            .resource_mut::<GpuWorldSurfaceParams>()
            .expect("Meadow installs its world surface before the season controller");
        // Ease the first bright film in linear light without shifting either endpoint.
        surface.coat_altitude[2] = winter_w * winter_w;
        if surface.palette_weight != autumn_w {
            surface.palette_weight = autumn_w;
            self.scene.tint_leaves(world, autumn_w);
        }
    }

    fn update_seasonal_props(&mut self, world: &mut World, t: f32, winter_w: f32) {
        let scene = &self.scene;
        let [lower, middle, upper, flowers, winter] = &mut self.group_scales;
        update_group(
            world,
            lower,
            1.0 - smoothstep(11.1, 12.1, t),
            std::iter::once(&scene.canopy_stages[0]).chain(&scene.bush_stage0),
        );
        update_group(
            world,
            middle,
            1.0 - smoothstep(8.6, 9.8, t),
            std::iter::once(&scene.canopy_stages[1]),
        );
        update_group(
            world,
            upper,
            1.0 - smoothstep(6.2, 7.3, t),
            std::iter::once(&scene.canopy_stages[2]).chain(&scene.bush_stage1),
        );
        update_group(
            world,
            flowers,
            1.0 - smoothstep(5.2, 6.2, t),
            scene.wildflowers.iter(),
        );
        update_group(
            world,
            winter,
            smoothstep(11.6, 12.6, t),
            scene.winter_props.iter(),
        );

        let clothes_vis = 1.0 - smoothstep(10.8, 11.7, t);
        for &g in &self.scene.garments {
            if clothes_vis < 0.02 {
                world.set_visible(g.entity, false);
            } else {
                world.set_visible(g.entity, true);
                let sway =
                    (t * 2.8 + g.phase).sin() * 0.16 + (t * 5.1 + g.phase * 1.7).sin() * 0.05;
                let rot = g.base_rot * Quat::from_rotation_x(sway);
                world.set_world_transform(
                    g.entity,
                    g.base_pos,
                    rot,
                    Some(Vec3::splat(clothes_vis)),
                );
            }
        }

        let target_grass_state = if winter_w > 0.65 {
            DataLayerState::Loaded
        } else {
            DataLayerState::Activated
        };
        if world.data_layer_state(MEADOW_GRASS_LAYER) != target_grass_state {
            world
                .set_data_layer_state(MEADOW_GRASS_LAYER, target_grass_state)
                .expect("Meadow always registers its grass-only FastGeo layer before ticking");
        }
    }

    fn update_runner_and_trails(&mut self, world: &mut World, winter_w: f32) -> Option<DVec3> {
        let desired_mode = if winter_w > 0.55 {
            ActiveStampMode::SnowFootprint
        } else {
            ActiveStampMode::GrassTrample
        };
        if self
            .active_stamp_mode
            .is_some_and(|mode| mode != desired_mode)
        {
            self.clear_dynamic_stamps(world);
        }

        let runner = world.spatial_sample(self.scene.runner_entity)?;
        let (rpos, rrot) = (runner.position, runner.rotation);
        let rx = rpos.x as f32;
        let rz = rpos.z as f32;
        let ground_y = terrain_height(rx, rz) as f64;
        if (rpos.y - ground_y).abs() > 0.01 {
            world.set_world_transform(
                self.scene.runner_entity,
                DVec3::new(rpos.x, ground_y, rpos.z),
                rrot,
                None,
            );
        }
        let fwd3 = rrot * Vec3::Z;
        let fwd2 = Vec2::new(fwd3.x, fwd3.z);
        let TrailEvents {
            trample: trample_opt,
            step: step_opt,
        } = self.trail.update(Vec2::new(rx, rz), fwd2);
        match desired_mode {
            ActiveStampMode::GrassTrample => {
                if let Some((pos_xz, dir_xz)) = trample_opt
                    && let Some(rvt) = world.resource_mut::<RvtWorld>()
                {
                    rvt.add_dynamic_stamp(
                        self.scene.rvt_vol,
                        GpuRvtStamp::grass_trample(
                            self.scene.rvt_vol,
                            [pos_xz.x, pos_xz.y],
                            [dir_xz.x, dir_xz.y],
                            0.95,
                            0.62,
                        ),
                    );
                    self.active_stamp_mode = Some(ActiveStampMode::GrassTrample);
                }
                None
            }
            ActiveStampMode::SnowFootprint => {
                let (step_xz, step_dir, is_left) = step_opt?;
                let side = Vec2::new(-step_dir.y, step_dir.x) * if is_left { 0.22 } else { -0.22 };
                let fx = step_xz.x + side.x;
                let fz = step_xz.y + side.y;
                let fy = terrain_height(fx, fz);
                if let Some(rvt) = world.resource_mut::<RvtWorld>() {
                    rvt.add_dynamic_stamp(
                        self.scene.rvt_vol,
                        GpuRvtStamp::snow_footprint(engine_render_api::rvt::SnowFootprintDesc {
                            vol: self.scene.rvt_vol,
                            center_xz: [fx, fz],
                            dir_xz: [step_dir.x, step_dir.y],
                            half_length_m: 0.38,
                            half_width_m: 0.25,
                            pit_depth_m: 0.30,
                            rim_height_m: 0.12,
                            cavity_ao: 0.62,
                        }),
                    );
                    rvt.request_preload(self.scene.rvt_vol, [f64::from(fx), f64::from(fz)], 4.5, 0);
                }
                self.active_stamp_mode = Some(ActiveStampMode::SnowFootprint);
                Some(DVec3::new(fx as f64, fy as f64, fz as f64))
            }
        }
    }

    fn emit_weather_vfx(
        &mut self,
        world: &mut World,
        dt: f32,
        autumn_w: f32,
        winter_w: f32,
        snow_step_pos: Option<DVec3>,
    ) {
        self.vfx_accum += dt.clamp(0.0, 0.05);
        let emit_interval = if winter_w > 0.4 {
            0.14
        } else if autumn_w > 0.4 {
            0.18
        } else {
            0.35
        };
        if snow_step_pos.is_none() && self.vfx_accum < emit_interval {
            return;
        }
        if let Some(vfx) = world.resource_mut::<VfxWorld>() {
            if let Some(step_p) = snow_step_pos {
                vfx.channel.publish_burst(VfxBurstEvent {
                    system: self.scene.vfx_step_puff,
                    position: step_p,
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    color_tint: [1.0, 1.0, 1.0],
                });
            }
            if self.vfx_accum >= emit_interval {
                self.vfx_accum = 0.0;
                let sys = if winter_w > 0.45 {
                    self.scene.vfx_snow
                } else if autumn_w > 0.45 {
                    self.scene.vfx_leaves
                } else {
                    self.scene.vfx_pollen
                };
                vfx.channel.publish_burst(VfxBurstEvent {
                    system: sys,
                    position: DVec3::new(0.0, 0.5, 1.5),
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    color_tint: [1.0, 1.0, 1.0],
                });
            }
        }
    }
}

/// The group owns these transforms. A stable weight does no entity lookups.
/// Always publish the terminal full scale, even after a short final step.
fn update_group<'a>(
    world: &mut World,
    previous: &mut f32,
    next: f32,
    props: impl Iterator<Item = &'a SeasonalProp>,
) {
    let next = if next < 0.02 { 0.0 } else { next };
    if *previous == next {
        return;
    }
    let visibility_changed = (*previous == 0.0) != (next == 0.0);
    *previous = next;
    for prop in props {
        if visibility_changed {
            world.set_visible(prop.entity, next != 0.0);
        }
        if next != 0.0 {
            world.set_world_transform(
                prop.entity,
                prop.base_pos,
                prop.base_rot,
                Some(prop.base_scale * next),
            );
        }
    }
}

#[cfg(test)]
mod tests;
