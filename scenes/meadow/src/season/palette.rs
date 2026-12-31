//! The ground and the foliage change color without editing shared material assets.

use super::{SeasonControllerDesc, SeasonalProp};
use crate::lerp3;
use engine_sim::authoring::{GpuWorldSurfaceParams, TintComponent, World};
use glam::{Mat3, Vec3};

pub(crate) const GROUND: [f32; 4] = [0.13, 0.36, 0.07, 1.0];
pub(crate) const PATCH: [f32; 3] = [0.34, 0.50, 0.08];
pub(super) const FOOTPATH: [f32; 3] = [0.30, 0.23, 0.12];

pub(crate) fn summer_surface() -> GpuWorldSurfaceParams {
    // The third anchor keeps the soil color fixed, even on partially covered
    // texels. A linear transform also commutes with AO and patch interpolation.
    let [r, g, b, _] = GROUND;
    let path = Vec3::from_array(FOOTPATH);
    let summer = Mat3::from_cols(Vec3::new(r, g, b), Vec3::from_array(PATCH), path);
    let autumn = Mat3::from_cols(
        Vec3::new(0.42, 0.25, 0.06),
        Vec3::new(0.58, 0.34, 0.08),
        path,
    );
    let rows = (autumn * summer.inverse()).transpose();
    GpuWorldSurfaceParams {
        palette_r: rows.x_axis.to_array(),
        palette_g: rows.y_axis.to_array(),
        palette_b: rows.z_axis.to_array(),
        coat_altitude: [-12.0, -8.0, 0.0, 1.0],
        coat_tint_rough: [0.88, 0.93, 1.0, 0.36],
        ground_tint_prop_alt: [1.0, 1.0, 1.0, -12.0],
        weather_and_globals: [0.0, -8.0, 0.0, 1.0 / 60.0],
        ..Default::default()
    }
}

/// Returns whether the dry palette changed and the leaf tints need updating.
pub(super) fn update_surface(world: &mut World, autumn_w: f32, winter_w: f32) -> bool {
    let current = world
        .resource::<GpuWorldSurfaceParams>()
        .expect("Meadow installs its world surface before the season controller");
    let tint_changed = current.palette_weight != autumn_w;
    // Ease the first bright film in linear light without shifting either endpoint.
    let coat = winter_w * winter_w;
    if tint_changed || current.coat_altitude[2] != coat {
        // The mutable borrow emits a structural event, even without a write.
        let surface = world
            .resource_mut::<GpuWorldSurfaceParams>()
            .expect("surface was just read");
        surface.coat_altitude[2] = coat;
        surface.palette_weight = autumn_w;
    }
    tint_changed
}

// A UNORM8 tint step represents 1/300 linear light with this neutral base.
// The authored leaf colors use hundredths, so both endpoints are exact.
const LEAF_SCALE: f32 = 255.0 / 300.0;
pub(crate) const LEAF_BASE: [f32; 4] = [LEAF_SCALE, LEAF_SCALE, LEAF_SCALE, 1.0];

fn tint_group<'a>(
    world: &mut World,
    props: impl Iterator<Item = &'a SeasonalProp>,
    color: [f32; 3],
) {
    let [r, g, b] = color.map(|v| v / LEAF_SCALE);
    for prop in props {
        world
            .component_mut::<TintComponent>(prop.entity)
            .expect("Meadow leaves spawn with a material and tint")
            .0 = [r, g, b, 1.0];
    }
}

impl SeasonControllerDesc {
    pub(super) fn tint_leaves(&self, world: &mut World, weight: f32) {
        tint_group(
            world,
            self.canopy_stages.iter(),
            lerp3([0.24, 0.56, 0.14], [0.76, 0.34, 0.09], weight),
        );
        tint_group(
            world,
            self.bush_stage0.iter().chain(&self.bush_stage1),
            lerp3([0.16, 0.44, 0.11], [0.64, 0.26, 0.07], weight),
        );
    }
}
