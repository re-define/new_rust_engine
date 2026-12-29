use super::View;
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_world::static_scene::StaticScene;
use engine_world::{MaterialComponent, MeshComponent, VisibilityComponent, World};
use glam::{DVec3, DVec4, Mat3, Quat, Vec3};
use std::collections::HashMap;

// A diagnostic key survives cell reactivation and page repacking. Report
// coincident keys separately so a collision cannot silently hide an event.
// Rotated spokes of an assembly can share a pivot, mesh and material.
pub(super) type Key = ([i64; 3], [i32; 9], AssetId, AssetId);

#[derive(Clone, Copy)]
pub(super) struct Placement {
    position: DVec3,
    bounds: DVec4,
    entity: Option<EntityId>,
    aggregate: Option<u32>,
}

#[derive(Default)]
pub(super) struct Catalog {
    pub(super) entries: HashMap<Key, Placement>,
    pub(super) coincident: usize,
    pub(super) cold: usize,
    // Only lossy alternatives have an entry. Never infer rendering policy
    // from the residency enum of the world cell containing a placement.
    pub(super) simplified: HashMap<u32, (DVec3, DVec3, f32)>,
}

fn fast_geo_asset(mesh: AssetId, assembly: AssetId) -> Option<AssetId> {
    if mesh.is_valid() {
        Some(mesh)
    } else if assembly.is_valid() {
        Some(assembly)
    } else {
        None
    }
}

impl Catalog {
    pub(super) fn insert(
        &mut self,
        (pos, bounds): (DVec3, DVec4),
        basis: Mat3,
        mesh: AssetId,
        material: AssetId,
        entity: Option<EntityId>,
        aggregate: Option<u32>,
    ) {
        let cm = pos.to_array().map(|v| (v * 100.).round() as i64);
        let linear = basis.to_cols_array().map(|x| (x * 10000.).round() as i32);
        let old = self.entries.insert(
            (cm, linear, mesh, material),
            Placement {
                position: pos,
                bounds,
                entity,
                aggregate,
            },
        );
        self.coincident += usize::from(old.is_some());
    }

    fn insert_fast_geo(
        &mut self,
        (pos, radius): (DVec3, f32),
        (rot, scale): (Quat, Vec3),
        mesh: AssetId,
        material: AssetId,
    ) {
        let basis = Mat3::from_quat(rot) * Mat3::from_diagonal(scale);
        self.insert(
            (pos, pos.extend(f64::from(radius))),
            basis,
            mesh,
            material,
            None,
            None,
        );
    }

    pub(super) fn collect(&mut self, world: &World) {
        self.entries.clear();
        self.coincident = 0;
        self.cold = 0;
        self.simplified.clear();
        self.collect_entities(world);
        self.collect_fast_geo(world);
        self.collect_static_scene(world);
    }

    fn collect_entities(&mut self, world: &World) {
        world.for_each_entity(|_, origin, residency, row| {
            if residency != engine_world::ChunkResidency::Activated
                || !row.tags.contains(T::SPATIALLY_LOADED)
                || row.tags.contains(T::MOVABLE)
                || !world
                    .component::<VisibilityComponent>(row.id)
                    .is_some_and(|v| v.0)
            {
                return;
            }
            if let Some(mesh) = world.component::<MeshComponent>(row.id) {
                let material = world
                    .component::<MaterialComponent>(row.id)
                    .map_or(AssetId::INVALID, |m| m.0);
                let pivot = origin + row.transform.pos().as_dvec3();
                let center = origin
                    + row
                        .transform
                        .to_mat4()
                        .transform_point3(Vec3::from_slice(&row.bounds))
                        .as_dvec3();
                self.insert(
                    (pivot, center.extend(f64::from(row.bounds[3]))),
                    Mat3::from_mat4(row.transform.to_mat4()),
                    mesh.0,
                    material,
                    Some(row.id),
                    None,
                );
            }
        });
    }

    fn collect_fast_geo(&mut self, world: &World) {
        for page in world.fast_geo_pages() {
            for cluster in &page.clusters {
                let Some(mesh) = fast_geo_asset(cluster.mesh, cluster.assembly) else {
                    continue;
                };
                cluster
                    .transforms
                    .for_each_world(|_, pos, rot, scale, radius| {
                        self.insert_fast_geo((pos, radius), (rot, scale), mesh, cluster.material);
                    });
            }
            for inst in &page.instances {
                let Some(mesh) = fast_geo_asset(inst.mesh, inst.assembly) else {
                    continue;
                };
                self.insert_fast_geo(
                    (inst.world_position, inst.bounds_radius),
                    (inst.rotation, inst.scale),
                    mesh,
                    inst.material,
                );
            }
        }
    }

    fn collect_static_scene(&mut self, world: &World) {
        let (Some(scene), Some(cut)) = (
            world.resource::<StaticScene>(),
            world.representation_selection(),
        ) else {
            return;
        };
        if let Some(index) = world.representation_index() {
            for node in index.nodes().iter().filter(|n| n.error_m > 0.) {
                for id in node.aggregate.clone() {
                    self.simplified
                        .insert(id, (node.min, node.max, node.error_m));
                }
            }
        }
        for &id in &cut.visible {
            let selected = scene.page(id);
            let ready = scene.is_ready(selected);
            self.cold += usize::from(!ready);
            let leaves = if selected.is_aggregate() {
                selected.sources.as_ref()
            } else {
                std::slice::from_ref(&id)
            };
            for &leaf in leaves {
                let page = scene.page(leaf);
                for row in &page.rows {
                    let model = row.model_at(DVec3::ZERO);
                    self.insert(
                        (
                            page.origin + model.w_axis.truncate().as_dvec3(),
                            (page.origin + row.center().as_dvec3())
                                .extend(f64::from(row.bounds[3])),
                        ),
                        Mat3::from_mat4(model),
                        page.mesh,
                        page.material,
                        None,
                        (ready && selected.is_aggregate()).then_some(id),
                    );
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Changes {
    pub(super) events: [usize; 2],
    pub(super) within: [usize; 2],
    pub(super) nearest: [Option<f64>; 2],
    pub(super) nearest_surface: [Option<f64>; 2],
    pub(super) surfaces_within: [usize; 2],
    pub(super) representations: usize,
    pub(super) replacements: usize,
    pub(super) simplified_changes: usize,
    pub(super) nearest_representation: Option<f64>,
    pub(super) nearest_simplified: Option<f64>,
    pub(super) max_visible_error_px: f64,
}

fn nearest(value: &mut Option<f64>, distance: f64) {
    *value = Some(value.map_or(distance, |d| d.min(distance)));
}

pub(super) fn compare(previous: &Catalog, current: &Catalog, view: &View) -> Changes {
    let mut changes = Changes::default();
    for (i, (a, b)) in [(current, previous), (previous, current)]
        .into_iter()
        .enumerate()
    {
        for (key, p) in &a.entries {
            let surface = view.near_surface(p.bounds);
            let d = view.distance(p.position);
            if surface.is_none() && d.is_none() {
                continue;
            }
            let other = b.entries.get(key);
            if other.is_none()
                && let Some(surface) = surface
            {
                nearest(&mut changes.nearest_surface[i], surface);
                for (count, radius) in changes.surfaces_within.iter_mut().zip([160., 320.]) {
                    *count += usize::from(surface <= radius);
                }
            }
            let simplified = p.aggregate.and_then(|id| a.simplified.get(&id));
            if i == 0
                && let Some(&(lo, hi, error)) = simplified
            {
                let d_min = view.eye.distance(view.eye.clamp(lo, hi));
                changes.max_visible_error_px = changes
                    .max_visible_error_px
                    .max(f64::from(error) * view.focal / d_min.max(f64::EPSILON));
            }
            let Some(d) = d else {
                continue;
            };
            if let Some(other) = other {
                if i == 0 {
                    // Aggregate-to-aggregate transitions are real cut changes too.
                    if p.aggregate != other.aggregate {
                        changes.representations += 1;
                        nearest(&mut changes.nearest_representation, d);
                        if simplified.is_some()
                            || other
                                .aggregate
                                .is_some_and(|id| b.simplified.contains_key(&id))
                        {
                            changes.simplified_changes += 1;
                            nearest(&mut changes.nearest_simplified, d);
                        }
                    }
                    changes.replacements += usize::from(p.entity != other.entity);
                }
                continue;
            }
            changes.events[i] += 1;
            for (count, radius) in changes.within.iter_mut().zip([160., 320.]) {
                *count += usize::from(d <= radius);
            }
            nearest(&mut changes.nearest[i], d);
        }
    }
    changes
}
