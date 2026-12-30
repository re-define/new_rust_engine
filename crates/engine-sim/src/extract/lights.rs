//! A lamp change never invalidates static mesh columns in the same spatial block.
use super::*;
use engine_core::EntityTags;
use engine_render_api::abi::GpuLight;
use engine_render_api::layout::draw_flags::{WORLD_LIGHT_CELL, WORLD_LIGHT_XZ, WORLD_LIGHT_Y};
use engine_render_api::layout::{GLOBAL_LIGHT_WORDS, LIGHT_GRID_FAR_METRES, MAX_LIGHTS};
use engine_render_api::snapshot::GpuLightHistory;
use engine_world::LightKind;

fn luminance(light: &GpuLight) -> f32 {
    let [r, g, b, power] = light.color_and_power;
    (r * 0.2126 + g * 0.7152 + b * 0.0722) * power
}

fn contribution(light: &GpuLight, relative: Vec3, reach: f32) -> f32 {
    // Projected solid angle times approximate incident power. Treat a camera
    // inside the influence as a full footprint and prefer the nearer source.
    let d2 = relative.length_squared();
    let footprint = (reach * reach / (d2 + 1e-3)).min(1.);
    luminance(light) * footprint / (1. + d2)
}

#[inline]
fn light_nearby(rel_pos: Vec3, half: Vec3, reach: f32) -> bool {
    (rel_pos.abs() - half).max(Vec3::ZERO).length_squared()
        <= (reach + WORLD_LIGHT_CELL as f32).powi(2)
}

fn encode_world_light(
    id: EntityId,
    light: &engine_world::LightComponent,
    rel_pos: Vec3,
    rotation: glam::Quat,
    tags: EntityTags,
) -> GpuLight {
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
    // Integer flags in a float lane preserve the 64-byte light ABI:
    // bit 0 = shape/two-sided, bit 1 = casts_shadows, bit 2 = movable.
    if light.casts_shadows {
        shape_params[3] += 2.0;
    }
    if tags.contains(EntityTags::MOVABLE) {
        shape_params[3] += 4.0;
    }
    // Upper 21 exact integer bits (bits 3..23) are a stable proposal key.
    // A collision can affect only proposal quality, never visibility or total energy.
    let key =
        (id.index.wrapping_mul(0x9e3779b9) ^ id.generation.wrapping_mul(0x85ebca6b)) & 0x1fffff;
    shape_params[3] += (key << 3) as f32;
    GpuLight {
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
    }
}

pub(super) type DirectionalLightEntry = (EntityId, GpuLight, bool);
pub(super) type LocalLightEntry = (EntityId, GpuLight, f32, Option<(u32, f32)>);

struct LightBuckets<'a> {
    secondary: &'a mut Vec<GpuLight>,
    directional: &'a mut Vec<DirectionalLightEntry>,
    local: &'a mut Vec<LocalLightEntry>,
    candidates: u32,
}

/// Inject transient dynamic point lights published via `SnapshotExtensions` (e.g., Niagara VFX bursts).
fn collect_dynamic_lights(
    extensions: &engine_render_api::SnapshotExtensions,
    camera: &CameraSnapshot,
    view: &ViewFrustum,
    half: Vec3,
    out: &mut LightBuckets<'_>,
) {
    let Some(dyn_lights) = extensions.get::<engine_render_api::DynamicLightPacket>() else {
        return;
    };
    for (vi, dl) in dyn_lights.0.iter().enumerate() {
        if dl.intensity <= 0.0 || dl.range <= 0.0 {
            continue;
        }
        let rel_pos = (DVec3::from_array(dl.position) - camera.world_pos).as_vec3();
        let reach = dl.range;
        let in_view = view.intersects(rel_pos, reach.max(0.1), LIGHT_GRID_FAR_METRES as f32);
        let nearby = light_nearby(rel_pos, half, reach);
        if !in_view && !nearby {
            continue;
        }
        out.candidates += 1;
        // Bit 2 (`4.0`) = `LIGHT_FLAG_MOVABLE` so VFX flashes never wipe static GI/Cache history.
        let key = ((0x7F00_0000u32 ^ (vi as u32).wrapping_mul(0x9e37_79b9)) & 0x1fffff) << 3;
        let gpu_l = GpuLight {
            pos_and_range: [rel_pos.x, rel_pos.y, rel_pos.z, reach],
            dir_and_type: [
                0.0,
                -1.0,
                0.0,
                LightKind::Point {
                    range: reach,
                    radius: dl.radius,
                }
                .type_code() as f32,
            ],
            color_and_power: [dl.color[0], dl.color[1], dl.color[2], dl.intensity],
            shape_params: [dl.radius.max(0.05), 0.0, 0.0, 4.0 + key as f32],
        };
        if nearby {
            out.secondary.push(gpu_l);
        }
        if in_view {
            let synth_id = EntityId::new(u32::MAX - 1024 - vi as u32, 1);
            out.local.push((
                synth_id,
                gpu_l,
                2.0 * contribution(&gpu_l, rel_pos, reach),
                None,
            ));
        }
    }
}

impl ExtractionCache {
    fn collect_world_lights(
        &self,
        world: &World,
        camera: &CameraSnapshot,
        view: &ViewFrustum,
        half: Vec3,
        out: &mut LightBuckets<'_>,
    ) {
        for (id, light) in world.query_activated::<engine_world::LightComponent>() {
            let engine_world::SpatialSample {
                position: pos,
                rotation: rot,
                tags,
                ..
            } = world
                .spatial_sample(id)
                .expect("live light has a spatial row");
            let (world_pos, rotation) = self.display.get(&id).copied().unwrap_or((pos, rot));
            out.candidates += 1;
            let rel_pos = (world_pos - camera.world_pos).as_vec3();
            let infinite = light.kind.is_infinite();
            let reach = light.kind.range()
                + match light.kind {
                    LightKind::TubeArea { length, .. } => 0.5 * length,
                    _ => 0.,
                };
            // A light beyond the last froxel cannot be evaluated by clustered
            // direct lighting. Test its full reach in view depth, not
            // Euclidean distance, before it can displace an on-screen lamp.
            let in_view =
                infinite || view.intersects(rel_pos, reach.max(0.1), LIGHT_GRID_FAR_METRES as f32);
            let nearby = !infinite && light_nearby(rel_pos, half, reach);
            if !in_view && !nearby {
                continue;
            }
            let gpu_l = encode_world_light(id, light, rel_pos, rotation, tags);
            if nearby {
                out.secondary.push(gpu_l);
            }
            if !in_view {
                continue;
            }
            if infinite {
                let caster =
                    matches!(light.kind, LightKind::Directional { .. }) && light.casts_shadows;
                out.directional.push((id, gpu_l, caster));
            } else {
                // Reuse the membership lookup. Entity generation survives
                // sorting and prevents a recycled index inheriting a light.
                let previous = self.retained_lights.get(&id).copied();
                let keep = if previous.is_some() { 1.15 } else { 1. };
                out.local.push((
                    id,
                    gpu_l,
                    keep * contribution(&gpu_l, rel_pos, reach),
                    previous,
                ));
            }
        }
    }

    pub(super) fn project_lights(
        &mut self,
        world: &World,
        camera: &CameraSnapshot,
        view: &ViewFrustum,
        extensions: &engine_render_api::SnapshotExtensions,
        secondary: &mut Vec<GpuLight>,
        history: &mut Vec<GpuLightHistory>,
    ) -> (Vec<GpuLight>, Vec<EntityId>, u32, [u32; 2]) {
        let half = Vec3::new(
            WORLD_LIGHT_XZ as f32,
            WORLD_LIGHT_Y as f32,
            WORLD_LIGHT_XZ as f32,
        ) * (0.5 * WORLD_LIGHT_CELL as f32);
        let mut directional = std::mem::take(&mut self.light_directional);
        directional.clear();
        let mut local = std::mem::take(&mut self.light_local);
        local.clear();
        let candidates = {
            let mut buckets = LightBuckets {
                secondary,
                directional: &mut directional,
                local: &mut local,
                candidates: 0,
            };
            self.collect_world_lights(world, camera, view, half, &mut buckets);
            collect_dynamic_lights(extensions, camera, view, half, &mut buckets);
            buckets.candidates
        };
        if secondary.len() > MAX_LIGHTS as usize {
            let score = |l: &GpuLight| {
                contribution(l, Vec3::from_slice(&l.pos_and_range), l.pos_and_range[3])
            };
            secondary.select_nth_unstable_by(MAX_LIGHTS as usize, |a, b| {
                score(b)
                    .total_cmp(&score(a))
                    .then_with(|| a.shape_params[3].total_cmp(&b.shape_params[3]))
            });
            secondary.truncate(MAX_LIGHTS as usize);
        }
        let visible = directional.len() + local.len();
        // The grid header has a separate capacity. Prioritize shadow casters
        // before reserving the remaining slots for local lamps.
        directional.sort_unstable_by_key(|(id, _, caster)| (!caster, id.to_u64()));
        directional.truncate((GLOBAL_LIGHT_WORDS - 1) as usize);
        let budget = MAX_LIGHTS as usize - directional.len();
        if local.len() > budget {
            local.select_nth_unstable_by(budget, |a, b| {
                b.2.total_cmp(&a.2)
                    .then_with(|| a.0.to_u64().cmp(&b.0.to_u64()))
            });
            local.truncate(budget);
        }
        // Only membership uses importance. Stable output order preserves
        // temporal proposal indices when two lamps exchange rank.
        local.sort_unstable_by_key(|(id, ..)| id.to_u64());
        self.retained_lights.clear();
        let mut primary_shadow_light_idx = u32::MAX;
        let count = directional.len() + local.len();
        let mut lights = reuse_vec(std::mem::take(&mut self.spare.lights), count);
        let mut light_entities = reuse_vec(std::mem::take(&mut self.spare.light_entities), count);
        history.clear();
        history.reserve(count);
        history.resize(directional.len(), GpuLightHistory::ABSENT);
        for (id, gpu_l, casts_shadows) in directional.drain(..) {
            light_entities.push(id);
            if casts_shadows && primary_shadow_light_idx == u32::MAX {
                primary_shadow_light_idx = lights.len() as u32;
            }
            lights.push(gpu_l);
        }
        for (id, light, _, previous) in local.drain(..) {
            let power = luminance(&light);
            history.push(match previous {
                Some((previous_index, old)) => GpuLightHistory {
                    previous_index,
                    power_ratio: if power > 0. { old / power } else { 0. },
                },
                None => GpuLightHistory::ABSENT,
            });
            self.retained_lights
                .insert(id, (lights.len() as u32, power));
            light_entities.push(id);
            lights.push(light);
        }
        self.light_directional = directional;
        self.light_local = local;

        (
            lights,
            light_entities,
            primary_shadow_light_idx,
            [candidates, (visible - count) as u32],
        )
    }
}
