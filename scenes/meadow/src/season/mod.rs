//! Central UE5-style `SeasonController`, interactive `GroundTrailField` (grass flattening +
//! winter snow footprints), Niagara seasonal weather VFX, and UAF runner behavior.

mod trail;
mod weather_vfx;

use crate::{lerp3, terrain::terrain_height};
use engine_assets::{AssetRegistry, GpuWorldSurfaceParams, MaterialAsset};
use engine_core::{AssetId, EntityId};
use engine_render_api::{
    GpuAtmosphereParams, GpuRvtStamp, GpuStylizedParams, RvtVolumeId, RvtWorld,
};
use engine_vfx::{VfxBurstEvent, VfxSystemId, VfxWorld};
use engine_world::{DataLayerId, DataLayerState};
use glam::{DVec3, Quat, Vec2, Vec3};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use trail::{GroundTrailField, TrailEvents};

pub use trail::MeadowRunnerBehavior;
pub(crate) use trail::meadow_footpath_stamps;
pub use weather_vfx::{
    autumn_leaves_vfx, summer_pollen_vfx, winter_footstep_puff_vfx, winter_snowfall_vfx,
};

pub const SEASON_CYCLE_SECONDS: f64 = 18.0;
pub const MEADOW_GRASS_LAYER: DataLayerId = DataLayerId(1);

use engine_core::smoothstep_range as smoothstep;

#[inline]
pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

/// Shared simulation clock aligning UAF runner choreography with `SeasonController` & camera track.
pub struct MeadowClock {
    start_s: AtomicU64,
}

impl MeadowClock {
    pub fn new() -> Self {
        Self {
            start_s: AtomicU64::new(u64::MAX),
        }
    }

    pub fn cycle_time(&self, game_s: f64) -> f64 {
        let bits = game_s.to_bits();
        let _ = self
            .start_s
            .compare_exchange(u64::MAX, bits, Ordering::AcqRel, Ordering::Acquire);
        let t0 = f64::from_bits(self.start_s.load(Ordering::Acquire));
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

pub struct SeasonalMaterials {
    pub terrain_id: AssetId,
    pub terrain_base: MaterialAsset,
    pub grass_id: AssetId,
    pub grass_base: MaterialAsset,
    pub canopy_id: AssetId,
    pub canopy_base: MaterialAsset,
    pub bush_id: AssetId,
    pub bush_base: MaterialAsset,
}

pub(crate) struct SeasonControllerDesc {
    pub clock: Arc<MeadowClock>,
    pub assets: Arc<AssetRegistry>,
    pub materials: SeasonalMaterials,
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

pub(crate) struct SeasonController {
    clock: Arc<MeadowClock>,
    assets: Arc<AssetRegistry>,
    materials: SeasonalMaterials,
    rvt_vol: RvtVolumeId,
    runner_entity: EntityId,
    canopy_stages: [SeasonalProp; 3],
    bush_stage0: Vec<SeasonalProp>,
    bush_stage1: Vec<SeasonalProp>,
    wildflowers: Vec<SeasonalProp>,
    garments: Vec<HangingGarment>,
    winter_props: Vec<SeasonalProp>,
    vfx_pollen: VfxSystemId,
    vfx_leaves: VfxSystemId,
    vfx_snow: VfxSystemId,
    vfx_step_puff: VfxSystemId,
    trail: GroundTrailField,
    /// `0` = none, `1` = Summer/Autumn RVT grass trampling, `2` = Winter RVT snow footprints.
    active_stamp_mode: u8,
    has_footpath_stamps: bool,
    last_time: f64,
    vfx_accum: f32,
    last_mat_key: (i32, i32),
}

impl SeasonController {
    pub(crate) fn new(desc: SeasonControllerDesc) -> Self {
        Self {
            clock: desc.clock,
            assets: desc.assets,
            materials: desc.materials,
            rvt_vol: desc.rvt_vol,
            runner_entity: desc.runner_entity,
            canopy_stages: desc.canopy_stages,
            bush_stage0: desc.bush_stage0,
            bush_stage1: desc.bush_stage1,
            wildflowers: desc.wildflowers,
            garments: desc.garments,
            winter_props: desc.winter_props,
            vfx_pollen: desc.vfx_pollen,
            vfx_leaves: desc.vfx_leaves,
            vfx_snow: desc.vfx_snow,
            vfx_step_puff: desc.vfx_step_puff,
            trail: GroundTrailField::default(),
            active_stamp_mode: 0,
            has_footpath_stamps: true,
            last_time: -1.0,
            vfx_accum: 0.0,
            last_mat_key: (-1, -1),
        }
    }

    pub fn tick(&mut self, world: &mut engine_world::World, game_s: f64, dt: f32) {
        let t = self.clock.cycle_time(game_s) as f32;
        if self.last_time > t as f64 + 1.0 {
            self.trail.clear();
            if self.active_stamp_mode != 0 {
                if let Some(rvt) = world.resource_mut::<RvtWorld>() {
                    rvt.clear_dynamic_stamps(self.rvt_vol);
                }
                self.active_stamp_mode = 0;
            }
        }
        self.last_time = t as f64;

        let autumn_w = smoothstep(5.4, 6.8, t);
        let winter_w = smoothstep(11.2, 12.6, t);

        self.update_environment_resources(world, t, dt, autumn_w, winter_w);
        self.update_seasonal_materials(world, autumn_w, winter_w);
        self.update_seasonal_props(world, t, winter_w);
        let snow_step_pos = self.update_runner_and_trails(world, winter_w);
        self.emit_weather_vfx(world, dt, autumn_w, winter_w, snow_step_pos);
    }

    fn update_environment_resources(
        &mut self,
        world: &mut engine_world::World,
        t: f32,
        dt: f32,
        autumn_w: f32,
        winter_w: f32,
    ) {
        let zenith = lerp3(
            lerp3([0.14, 0.58, 2.15], [0.10, 0.38, 1.65], autumn_w),
            [0.05, 0.16, 1.48],
            winter_w,
        );
        let horizon = lerp3(
            lerp3([1.45, 2.25, 2.75], [1.65, 1.78, 1.72], autumn_w),
            [1.55, 1.85, 2.38],
            winter_w,
        );
        let cloud_cov = lerp(lerp(0.72, 0.42, autumn_w), 0.34, winter_w);
        let cloud_puff = lerp(lerp(1.24, 0.74, autumn_w), 0.62, winter_w);
        let cloud_lit = lerp3(
            lerp3([4.20, 4.10, 3.85], [3.85, 3.05, 2.25], autumn_w),
            [2.95, 3.15, 3.65],
            winter_w,
        );
        let cloud_shd = lerp3(
            lerp3([0.72, 1.18, 2.15], [0.68, 0.85, 1.48], autumn_w),
            [0.36, 0.58, 1.48],
            winter_w,
        );
        let pen_color = lerp3(
            lerp3([0.78, 1.24, 0.64], [1.38, 0.78, 0.38], autumn_w),
            [0.58, 0.74, 1.48],
            winter_w,
        );
        let shd_tint = lerp3(
            lerp3([0.52, 0.76, 1.32], [0.56, 0.68, 1.24], autumn_w),
            [0.38, 0.58, 1.52],
            winter_w,
        );
        let pen_strength = lerp(lerp(1.55, 1.75, autumn_w), 1.80, winter_w);

        let stylized = GpuStylizedParams {
            penumbra_params: [pen_strength, 0.34, 0.25, 0.60],
            penumbra_color_range: [pen_color[0], pen_color[1], pen_color[2], 1.15],
            shadow_tint_sky: [shd_tint[0], shd_tint[1], shd_tint[2], 1.0],
            sky_zenith_cloud: [zenith[0], zenith[1], zenith[2], cloud_cov],
            sky_horizon_haze: [horizon[0], horizon[1], horizon[2], lerp(0.76, 0.88, winter_w)],
            cloud_lit_params: [cloud_lit[0], cloud_lit[1], cloud_lit[2], cloud_puff],
            cloud_shadow_drift: [cloud_shd[0], cloud_shd[1], cloud_shd[2], t * 0.012],
        };
        if let Some(res) = world.resource_mut::<GpuStylizedParams>() {
            *res = stylized;
        } else {
            world.insert_resource(stylized);
        }

        let world_surface = GpuWorldSurfaceParams {
            triplanar_scales: [0.06, 0.08, 0.07, 0.05],
            coat_altitude: [-12.0, -8.0, winter_w, 1.0],
            coat_tint_rough: [0.88, 0.93, 1.0, 0.36],
            strata_tint_strength: [1.0, 1.0, 1.0, 0.0],
            strata_mask_params: [0.0, 100.0, 0.50, 0.85],
            ground_mask_params: [100.0, 200.0, 0.65, 0.88],
            ground_tint_prop_alt: [1.0, 1.0, 1.0, -12.0],
            weather_and_globals: [0.0, -8.0, 0.0, dt.max(1.0 / 120.0)],
        };
        if let Some(res) = world.resource_mut::<GpuWorldSurfaceParams>() {
            *res = world_surface;
        } else {
            world.insert_resource(world_surface);
        }

        let atmosphere = GpuAtmosphereParams {
            aerial_and_airglow: [horizon[0], horizon[1], horizon[2], 0.22],
            horizon_haze: [36.0, 145.0, 80.0, 0.0],
            cloud_layer: [1250.0, 320.0, 0.0, 1.6],
            cloud_wind: [4.0, 1.0, 6200.0, 0.95],
            atmosphere_globals: [0.18, 0.0, 0.0, 0.0],
        };
        if let Some(res) = world.resource_mut::<GpuAtmosphereParams>() {
            *res = atmosphere;
        } else {
            world.insert_resource(atmosphere);
        }

        if winter_w > 0.35 && self.has_footpath_stamps {
            if let Some(rvt) = world.resource_mut::<RvtWorld>() {
                rvt.clear_static_stamps(self.rvt_vol);
            }
            self.has_footpath_stamps = false;
        } else if winter_w < 0.20 && !self.has_footpath_stamps {
            if let Some(rvt) = world.resource_mut::<RvtWorld>() {
                for stamp in meadow_footpath_stamps(self.rvt_vol) {
                    rvt.add_static_stamp(self.rvt_vol, stamp);
                }
            }
            self.has_footpath_stamps = true;
        }
    }

    fn update_seasonal_materials(
        &mut self,
        world: &mut engine_world::World,
        autumn_w: f32,
        winter_w: f32,
    ) {
        let key = (
            (autumn_w * 50.0).round() as i32,
            (winter_w * 50.0).round() as i32,
        );
        if key == self.last_mat_key {
            return;
        }
        self.last_mat_key = key;

        let grass_pri = lerp3(
            lerp3([0.13, 0.36, 0.07], [0.42, 0.25, 0.06], autumn_w),
            [0.84, 0.89, 0.96],
            winter_w,
        );
        let grass_sec = lerp3(
            lerp3([0.34, 0.50, 0.08], [0.58, 0.34, 0.08], autumn_w),
            [0.92, 0.95, 1.0],
            winter_w,
        );
        let grass_tip = lerp3(
            lerp3([0.48, 0.64, 0.12], [0.74, 0.46, 0.10], autumn_w),
            [0.96, 0.98, 1.0],
            winter_w,
        );

        let mut terr = self.materials.terrain_base.clone();
        terr.base_color = [grass_pri[0], grass_pri[1], grass_pri[2], 1.0];
        terr.vertex_palette_secondary = grass_sec;
        terr.vertex_palette_tip = grass_tip;
        self.assets.insert_with_id(self.materials.terrain_id, terr);

        let mut gr = self.materials.grass_base.clone();
        gr.base_color = [grass_pri[0], grass_pri[1], grass_pri[2], 1.0];
        gr.vertex_palette_secondary = grass_sec;
        gr.vertex_palette_tip = grass_tip;
        self.assets.insert_with_id(self.materials.grass_id, gr);

        let leaf_can = lerp3([0.24, 0.56, 0.14], [0.76, 0.34, 0.09], autumn_w);
        let leaf_bsh = lerp3([0.16, 0.44, 0.11], [0.64, 0.26, 0.07], autumn_w);

        let mut can = self.materials.canopy_base.clone();
        can.base_color = [leaf_can[0], leaf_can[1], leaf_can[2], 1.0];
        self.assets.insert_with_id(self.materials.canopy_id, can);

        let mut bush = self.materials.bush_base.clone();
        bush.base_color = [leaf_bsh[0], leaf_bsh[1], leaf_bsh[2], 1.0];
        self.assets.insert_with_id(self.materials.bush_id, bush);

        if let Some(rvt) = world.resource_mut::<RvtWorld>() {
            rvt.invalidate_all(self.rvt_vol);
        }
    }

    fn update_seasonal_props(&self, world: &mut engine_world::World, t: f32, winter_w: f32) {
        let stage2_vis = 1.0 - smoothstep(6.2, 7.3, t);
        let stage1_vis = 1.0 - smoothstep(8.6, 9.8, t);
        let stage0_vis = 1.0 - smoothstep(11.1, 12.1, t);
        for (prop, s) in self.canopy_stages.iter().zip([stage0_vis, stage1_vis, stage2_vis]) {
            apply_prop_visibility(world, *prop, s);
        }
        for &b in &self.bush_stage1 {
            apply_prop_visibility(world, b, stage2_vis);
        }
        for &b in &self.bush_stage0 {
            apply_prop_visibility(world, b, stage0_vis);
        }

        let flower_vis = 1.0 - smoothstep(5.2, 6.2, t);
        for &fl in &self.wildflowers {
            apply_prop_visibility(world, fl, flower_vis);
        }

        let clothes_vis = 1.0 - smoothstep(10.8, 11.7, t);
        for &g in &self.garments {
            if clothes_vis < 0.02 {
                world.set_visible(g.entity, false);
            } else {
                world.set_visible(g.entity, true);
                let sway = (t * 2.8 + g.phase).sin() * 0.16 + (t * 5.1 + g.phase * 1.7).sin() * 0.05;
                let rot = g.base_rot * Quat::from_rotation_x(sway);
                world.set_world_transform(g.entity, g.base_pos, rot, Some(Vec3::splat(clothes_vis)));
            }
        }

        let snowman_vis = smoothstep(11.6, 12.6, t);
        for &wp in &self.winter_props {
            apply_prop_visibility(world, wp, snowman_vis);
        }

        let target_grass_state = if winter_w > 0.65 {
            DataLayerState::Loaded
        } else {
            DataLayerState::Activated
        };
        if world.data_layer_state(MEADOW_GRASS_LAYER) != target_grass_state {
            let _ = world.set_data_layer_state(MEADOW_GRASS_LAYER, target_grass_state);
        }
    }

    fn update_runner_and_trails(
        &mut self,
        world: &mut engine_world::World,
        winter_w: f32,
    ) -> Option<DVec3> {
        let desired_stamp_mode = if winter_w > 0.55 { 2u8 } else { 1u8 };
        if self.active_stamp_mode != 0 && self.active_stamp_mode != desired_stamp_mode {
            if let Some(rvt) = world.resource_mut::<RvtWorld>() {
                rvt.clear_dynamic_stamps(self.rvt_vol);
            }
            self.active_stamp_mode = 0;
        }

        let rpos = world.world_position(self.runner_entity)?;
        let rx = rpos.x as f32;
        let rz = rpos.z as f32;
        let ground_y = terrain_height(rx, rz) as f64;
        let rrot = world
            .get_row(self.runner_entity)
            .map_or(Quat::IDENTITY, |r| r.transform.rot());
        if (rpos.y - ground_y).abs() > 0.01 {
            world.set_world_transform(
                self.runner_entity,
                DVec3::new(rpos.x, ground_y, rpos.z),
                rrot,
                None,
            );
        }
        let fwd3 = rrot * Vec3::Z;
        let fwd2 = Vec2::new(fwd3.x, fwd3.z).normalize_or(Vec2::X);
        let TrailEvents {
            trample: trample_opt,
            step: step_opt,
        } = self.trail.update(Vec2::new(rx, rz), fwd2);
        if desired_stamp_mode == 1 {
            if let Some((pos_xz, dir_xz)) = trample_opt
                && let Some(rvt) = world.resource_mut::<RvtWorld>()
            {
                rvt.add_dynamic_stamp(
                    self.rvt_vol,
                    GpuRvtStamp::grass_trample(
                        self.rvt_vol,
                        [pos_xz.x, pos_xz.y],
                        [dir_xz.x, dir_xz.y],
                        0.95,
                        0.62,
                    ),
                );
                self.active_stamp_mode = 1;
            }
            None
        } else if let Some((step_xz, step_dir, is_left)) = step_opt {
            let side = Vec2::new(-step_dir.y, step_dir.x) * if is_left { 0.22 } else { -0.22 };
            let fx = step_xz.x + side.x;
            let fz = step_xz.y + side.y;
            let fy = terrain_height(fx, fz);
            if let Some(rvt) = world.resource_mut::<RvtWorld>() {
                rvt.add_dynamic_stamp(
                    self.rvt_vol,
                    GpuRvtStamp::snow_footprint(
                        self.rvt_vol,
                        [fx, fz],
                        [step_dir.x, step_dir.y],
                        0.38,
                        0.25,
                        0.30,
                        0.12,
                        0.62,
                    ),
                );
                rvt.request_preload(self.rvt_vol, [f64::from(fx), f64::from(fz)], 4.5, 0);
            }
            self.active_stamp_mode = 2;
            Some(DVec3::new(fx as f64, fy as f64, fz as f64))
        } else {
            None
        }
    }

    fn emit_weather_vfx(
        &mut self,
        world: &mut engine_world::World,
        dt: f32,
        autumn_w: f32,
        winter_w: f32,
        snow_step_pos: Option<DVec3>,
    ) {
        self.vfx_accum += dt.clamp(0.0, 0.05);
        if let Some(vfx) = world.resource_mut::<VfxWorld>() {
            if let Some(step_p) = snow_step_pos {
                vfx.channel.publish_burst(VfxBurstEvent {
                    system: self.vfx_step_puff,
                    position: step_p,
                    rotation: Quat::IDENTITY,
                    scale: 1.0,
                    color_tint: [1.0, 1.0, 1.0],
                });
            }
            let emit_interval = if winter_w > 0.4 {
                0.14
            } else if autumn_w > 0.4 {
                0.18
            } else {
                0.35
            };
            if self.vfx_accum >= emit_interval {
                self.vfx_accum = 0.0;
                let sys = if winter_w > 0.45 {
                    self.vfx_snow
                } else if autumn_w > 0.45 {
                    self.vfx_leaves
                } else {
                    self.vfx_pollen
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

fn apply_prop_visibility(world: &mut engine_world::World, prop: SeasonalProp, vis: f32) {
    if vis < 0.02 {
        world.set_visible(prop.entity, false);
    } else {
        let was_visible = world.is_visible(prop.entity);
        world.set_visible(prop.entity, true);
        if !was_visible || vis < 0.999 {
            world.set_world_transform(
                prop.entity,
                prop.base_pos,
                prop.base_rot,
                Some(prop.base_scale * vis),
            );
        }
    }
}
