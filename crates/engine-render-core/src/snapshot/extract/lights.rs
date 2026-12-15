//! A lamp change never invalidates static mesh columns in the same spatial block.
use super::*;
use crate::layout::{GLOBAL_LIGHT_WORDS, LIGHT_GRID_FAR_METRES, MAX_LIGHTS};

fn contribution(light: &GpuLight, relative: Vec3, reach: f32) -> f32 {
    // Projected solid angle times approximate incident power. Treat a camera
    // inside the influence as a full footprint and prefer the nearer source.
    let [r, g, b, power] = light.color_and_power;
    let d2 = relative.length_squared();
    let footprint = (reach * reach / (d2 + 1e-3)).min(1.);
    (r * 0.2126 + g * 0.7152 + b * 0.0722) * power * footprint / (1. + d2)
}

impl ExtractionCache {
    pub(super) fn project_lights(
        &mut self,
        world: &World,
        camera: &CameraSnapshot,
        view: &ViewFrustum,
    ) -> (Vec<GpuLight>, Vec<EntityId>, u32, [u32; 2]) {
        let mut candidates = 0;
        let mut dir_lights = Vec::new();
        let mut local_lights = Vec::new();
        for (id, light) in world.query::<engine_world::LightComponent>() {
            let Some(row) = world.get_row(id) else {
                continue;
            };
            let (world_pos, rotation) = self
                .display
                .get(&id)
                .copied()
                .unwrap_or_else(|| (world.world_position(id).unwrap(), row.transform.rot()));
            candidates += 1;
            let rel_pos = (world_pos - camera.world_pos).as_vec3();
            let infinite = light.kind.is_infinite();
            let reach = light.kind.range()
                + match light.kind {
                    LightKind::TubeArea { length, .. } => 0.5 * length,
                    _ => 0.,
                };
            // A light beyond the last froxel cannot be evaluated by either
            // direct lighting or fog. Test its full reach in view depth, not
            // Euclidean distance, before it can displace an on-screen lamp.
            if !infinite && !view.intersects(rel_pos, reach.max(0.1), LIGHT_GRID_FAR_METRES as f32)
            {
                continue;
            }
            let aim_dir = (rotation * Vec3::NEG_Z).normalize_or_zero();
            let (mut shape_params, range) = match light.kind {
                LightKind::Directional {
                    angular_radius_deg,
                    sky_fraction,
                } => ([angular_radius_deg, 0.0, sky_fraction, 0.0], 0.0),
                LightKind::Point { range, radius } => ([radius, 0.0, 0.0, 0.0], range),
                LightKind::Spot {
                    range,
                    inner_cone_deg,
                    outer_cone_deg,
                    radius,
                } => (
                    [
                        radius,
                        inner_cone_deg.to_radians().cos(),
                        outer_cone_deg.to_radians().cos(),
                        0.0,
                    ],
                    range,
                ),
                LightKind::RectArea {
                    width,
                    height,
                    range,
                    two_sided,
                } => (
                    [width, height, 0.0, if two_sided { 1.0 } else { 0.0 }],
                    range,
                ),
                LightKind::DiskArea {
                    radius,
                    range,
                    two_sided,
                } => ([radius, 0.0, 0.0, if two_sided { 1.0 } else { 0.0 }], range),
                LightKind::TubeArea {
                    length,
                    radius,
                    range,
                } => ([radius, length, 0.0, 0.0], range),
                LightKind::Hemisphere { ground_color } => (
                    [ground_color[0], ground_color[1], ground_color[2], 0.0],
                    0.0,
                ),
            };
            // Integer flags in a float lane preserve the 64-byte light ABI.
            if light.casts_shadows {
                shape_params[3] += 2.0;
            }
            let gpu_l = GpuLight {
                pos_and_range: [rel_pos.x, rel_pos.y, rel_pos.z, range],
                dir_and_type: [
                    aim_dir.x,
                    aim_dir.y,
                    aim_dir.z,
                    light.kind.type_code() as f32,
                ],
                color_and_power: [
                    light.color[0],
                    light.color[1],
                    light.color[2],
                    light.intensity,
                ],
                shape_params,
            };
            if infinite {
                let caster =
                    matches!(light.kind, LightKind::Directional { .. }) && light.casts_shadows;
                dir_lights.push((row.id, gpu_l, caster));
            } else {
                let keep = if self.retained_lights.contains(&id) {
                    1.15
                } else {
                    1.
                };
                local_lights.push((row.id, gpu_l, keep * contribution(&gpu_l, rel_pos, reach)));
            }
        }
        let visible = dir_lights.len() + local_lights.len();
        // The grid header has a separate capacity. Prioritize shadow casters
        // before reserving the remaining slots for local lamps.
        dir_lights.sort_unstable_by_key(|(id, _, caster)| (!caster, id.to_u64()));
        dir_lights.truncate((GLOBAL_LIGHT_WORDS - 1) as usize);
        let budget = MAX_LIGHTS as usize - dir_lights.len();
        if local_lights.len() > budget {
            local_lights.select_nth_unstable_by(budget, |a, b| {
                b.2.total_cmp(&a.2)
                    .then_with(|| a.0.to_u64().cmp(&b.0.to_u64()))
            });
            local_lights.truncate(budget);
        }
        // Only membership uses importance. Stable output order preserves
        // temporal proposal indices when two lamps exchange rank.
        local_lights.sort_unstable_by_key(|(id, ..)| id.to_u64());
        self.retained_lights.clear();
        let mut primary_shadow_light_idx = u32::MAX;
        let count = dir_lights.len() + local_lights.len();
        let mut lights = reuse_vec(std::mem::take(&mut self.spare.lights), count);
        let mut light_entities = reuse_vec(std::mem::take(&mut self.spare.light_entities), count);
        for (id, gpu_l, casts_shadows) in dir_lights {
            light_entities.push(id);
            if casts_shadows && primary_shadow_light_idx == u32::MAX {
                primary_shadow_light_idx = lights.len() as u32;
            }
            lights.push(gpu_l);
        }
        for (id, light, _) in local_lights {
            self.retained_lights.insert(id);
            light_entities.push(id);
            lights.push(light);
        }

        (
            lights,
            light_entities,
            primary_shadow_light_idx,
            [candidates, (visible - count) as u32],
        )
    }
}
