//! A lamp change never invalidates static mesh columns in the same spatial block.
use super::*;

impl ExtractionCache {
    pub(super) fn project_lights(
        &mut self,
        world: &World,
        camera: &CameraSnapshot,
    ) -> (Vec<GpuLight>, Vec<EntityId>, u32) {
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
            let rel_pos = (world_pos - camera.world_pos).as_vec3();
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
            if matches!(light.kind, LightKind::Directional { .. }) {
                dir_lights.push((row.id, gpu_l, light.casts_shadows));
            } else {
                local_lights.push((row.id, gpu_l));
            }
        }
        // Stable light indices across archetype moves, independent of component page order.
        dir_lights.sort_unstable_by_key(|(id, ..)| id.to_u64());
        local_lights.sort_unstable_by_key(|(id, _)| id.to_u64());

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
        for (id, light) in local_lights {
            light_entities.push(id);
            lights.push(light);
        }

        (lights, light_entities, primary_shadow_light_idx)
    }
}
