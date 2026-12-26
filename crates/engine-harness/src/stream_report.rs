//! Opt-in image-independent coverage audit. Compare logical placements, even
//! when several of them now draw through one generated mesh. The frustum tests
//! the current camera against both sets, so merely panning is not a removal.
use anyhow::Result;
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_render_core::CameraSnapshot;
use engine_world::static_scene::StaticScene;
use engine_world::{MaterialComponent, MeshComponent, VisibilityComponent, World};
use glam::{DVec3, DVec4, Mat3};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

pub struct View {
    eye: DVec3,
    forward: DVec3,
    right: DVec3,
    up: DVec3,
    tan_x: f64,
    tan_y: f64,
    near: f64,
    focal: f64,
}
impl View {
    pub fn rendered(camera: &CameraSnapshot, (eye, target): (DVec3, DVec3)) -> Self {
        let forward = (target - eye).normalize_or(DVec3::NEG_Z);
        let ref_up = if forward.y.abs() > 0.999 {
            DVec3::Z
        } else {
            DVec3::Y
        };
        let right = forward.cross(ref_up).normalize();
        let tan_y = f64::from(camera.fov_y_rad * 0.5).tan();
        Self {
            eye,
            forward,
            right,
            up: right.cross(forward),
            tan_x: tan_y * f64::from(camera.aspect),
            tan_y,
            near: camera.near.into(),
            focal: 0.5 * f64::from(camera.height) / tan_y,
        }
    }

    // The pivot of an overhang or tower can lie outside the frustum. This
    // conservative bound measures possible coverage, not actual visibility.
    fn near_surface(&self, sphere: DVec4) -> Option<f64> {
        let delta = sphere.truncate() - self.eye;
        let depth = delta.dot(self.forward);
        let radius = sphere.w;
        (depth + radius >= self.near
            && delta.dot(self.right).abs()
                <= depth * self.tan_x + radius * (1. + self.tan_x * self.tan_x).sqrt()
            && delta.dot(self.up).abs()
                <= depth * self.tan_y + radius * (1. + self.tan_y * self.tan_y).sqrt())
        .then(|| (delta.length() - radius).max(0.))
    }
    fn distance(&self, position: DVec3) -> Option<f64> {
        let d = position - self.eye;
        let z = d.dot(self.forward);
        (z >= self.near
            && d.dot(self.right).abs() <= z * self.tan_x
            && d.dot(self.up).abs() <= z * self.tan_y)
            .then(|| d.length())
    }
}

// A diagnostic key survives cell reactivation and page repacking. Report
// coincident keys separately so a collision cannot silently hide an event.
// Rotated spokes of an assembly can share a pivot, mesh and material.
type Key = ([i64; 3], [i32; 9], AssetId, AssetId);
#[derive(Clone, Copy)]
struct Placement {
    position: DVec3,
    bounds: DVec4,
    entity: Option<EntityId>,
    aggregate: Option<u32>,
}
#[derive(Default)]
struct Catalog {
    entries: HashMap<Key, Placement>,
    coincident: usize,
    cold: usize,
    // Only lossy alternatives have an entry. Never infer rendering policy
    // from the residency enum of the world cell containing a placement.
    simplified: HashMap<u32, (DVec3, DVec3, f32)>,
}
impl Catalog {
    fn insert(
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
    fn collect(&mut self, world: &World) {
        self.entries.clear();
        self.coincident = 0;
        self.cold = 0;
        self.simplified.clear();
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
                        .transform_point3(glam::Vec3::from_slice(&row.bounds))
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
        for page in world.fast_geo_pages() {
            for cluster in &page.clusters {
                let mesh = if cluster.mesh.is_valid() {
                    cluster.mesh
                } else if cluster.assembly.is_valid() {
                    cluster.assembly
                } else {
                    continue;
                };
                cluster
                    .transforms
                    .for_each_world(|_, pos, rot, scale, radius| {
                        let basis = Mat3::from_quat(rot) * Mat3::from_diagonal(scale);
                        self.insert(
                            (pos, pos.extend(f64::from(radius))),
                            basis,
                            mesh,
                            cluster.material,
                            None,
                            None,
                        );
                    });
            }
            for inst in &page.instances {
                let mesh = if inst.mesh.is_valid() {
                    inst.mesh
                } else if inst.assembly.is_valid() {
                    inst.assembly
                } else {
                    continue;
                };
                let basis = Mat3::from_quat(inst.rotation) * Mat3::from_diagonal(inst.scale);
                self.insert(
                    (
                        inst.world_position,
                        inst.world_position.extend(f64::from(inst.bounds_radius)),
                    ),
                    basis,
                    mesh,
                    inst.material,
                    None,
                    None,
                );
            }
        }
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
struct Changes {
    events: [usize; 2],
    within: [usize; 2],
    nearest: [Option<f64>; 2],
    nearest_surface: [Option<f64>; 2],
    surfaces_within: [usize; 2],
    representations: usize,
    replacements: usize,
    simplified_changes: usize,
    nearest_representation: Option<f64>,
    nearest_simplified: Option<f64>,
    max_visible_error_px: f64,
}
fn nearest(value: &mut Option<f64>, distance: f64) {
    *value = Some(value.map_or(distance, |d| d.min(distance)));
}
fn compare(previous: &Catalog, current: &Catalog, view: &View) -> Changes {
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

/// Synchronous readback only. Benchmark telemetry can belong to an
/// earlier submit and must not be attributed to the current camera.
pub struct VideoSample {
    pub index: u32,
    pub pts_s: f64,
    pub luma: f64,
    pub dark_pct: f64,
    pub overlap_rows: u32,
    pub clipped: u32,
}

pub struct Report {
    out: BufWriter<File>,
    previous: Catalog,
    current: Catalog,
}
impl Report {
    pub fn start(path: &Path, world: &World) -> Result<Self> {
        println!("Streaming audit enabled. Per-frame catalog scans affect wall throughput.");
        let mut out = crate::gpu_report::csv_writer(path)?;
        writeln!(
            out,
            "frame,logical_static,coincident_keys,added,removed,within_160m,within_320m,representation_changes,entity_changes,nearest_added_m,nearest_removed_m,cold_aggregates,live_entities,committed,deferred,pending_reads,activated_cells,loaded_cells,fast_geo_clusters,hlod_warmup_held,nearest_representation_m,simplified_changes,nearest_simplified_m,max_visible_error_px,bounds_within_160m,bounds_within_320m,nearest_added_bound_m,nearest_removed_bound_m,eye_x,eye_y,eye_z,hlod_switches,video_frame,pts_s,luma,dark_pct,overlap_rows,clipped"
        )?;
        let mut previous = Catalog::default();
        previous.collect(world);
        Ok(Self {
            out,
            previous,
            current: Catalog::default(),
        })
    }
    pub fn record(
        &mut self,
        frame: u64,
        world: &World,
        view: View,
        video: Option<VideoSample>,
    ) -> Result<()> {
        self.current.collect(world);
        let ch = compare(&self.previous, &self.current, &view);
        let s = world.last_streaming_stats;
        let [
            near_add,
            near_del,
            near_repr,
            near_lossy,
            add_bound,
            del_bound,
        ] = [
            ch.nearest[0],
            ch.nearest[1],
            ch.nearest_representation,
            ch.nearest_simplified,
            ch.nearest_surface[0],
            ch.nearest_surface[1],
        ]
        .map(|d| d.map_or_else(String::new, |v| format!("{v:.2}")));
        write!(
            self.out,
            "{frame},{},{},{},{},{},{},{},{},{near_add},{near_del},{},{},{},{},{},{},{},{},{},{near_repr},{},{near_lossy},{:.4},{},{},{add_bound},{del_bound}",
            self.current.entries.len(),
            self.current.coincident,
            ch.events[0],
            ch.events[1],
            ch.within[0],
            ch.within[1],
            ch.representations,
            ch.replacements,
            self.current.cold,
            s.total_entities,
            s.committed_entities,
            s.deferred_transitions,
            s.pending_reads,
            s.activated_chunks,
            s.loaded_chunks,
            s.fast_geo_clusters,
            s.hlod_warmup_held,
            ch.simplified_changes,
            ch.max_visible_error_px,
            ch.surfaces_within[0],
            ch.surfaces_within[1]
        )?;
        let [x, y, z] = view.eye.to_array();
        let switches = world
            .representation_selection()
            .map_or(0, |s| s.stats.switches);
        write!(self.out, ",{x:.4},{y:.4},{z:.4},{switches}")?;
        if let Some(sample) = video {
            writeln!(
                self.out,
                ",{},{:.6},{:.4},{:.4},{},{}",
                sample.index,
                sample.pts_s,
                sample.luma,
                sample.dark_pct,
                sample.overlap_rows,
                sample.clipped
            )?;
        } else {
            writeln!(self.out, ",,,,,,")?;
        }
        std::mem::swap(&mut self.previous, &mut self.current);
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        self.out.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn point(position: DVec3) -> (DVec3, DVec4) {
        (position, position.extend(0.))
    }
    #[test]
    fn distinguish_repeated_meshes_with_a_shared_pivot() {
        let mut c = Catalog::default();
        for i in 0..=4 {
            c.insert(
                point(DVec3::ZERO),
                Mat3::from_rotation_y(i as f32 * std::f32::consts::FRAC_PI_2),
                AssetId(1),
                AssetId(2),
                None,
                None,
            );
        }
        assert_eq!(c.entries.len(), 4);
        assert_eq!(c.coincident, 1);
    }
    #[test]
    fn distinguish_representation_and_generation_changes_from_holes() {
        let view = View {
            eye: DVec3::ZERO,
            forward: DVec3::Z,
            right: -DVec3::X,
            up: DVec3::Y,
            tan_x: 1.,
            tan_y: 1.,
            near: 0.1,
            focal: 540.,
        };
        let (mut a, mut b) = (Catalog::default(), Catalog::default());
        for (c, i) in [(&mut a, 1), (&mut b, 2)] {
            c.insert(
                point(DVec3::Z * 10.),
                Mat3::IDENTITY,
                AssetId(4),
                AssetId(1),
                None,
                (i == 2).then_some(5),
            );
            c.insert(
                point(DVec3::Z * 20.),
                Mat3::IDENTITY,
                AssetId(5),
                AssetId(1),
                Some(EntityId {
                    index: 3,
                    generation: i,
                }),
                None,
            );
        }
        for p in [DVec3::Z * 60., -DVec3::Z, DVec3::X * 2. + DVec3::Z] {
            a.insert(point(p), Mat3::IDENTITY, AssetId(4), AssetId(1), None, None);
        }
        b.insert(
            point(DVec3::Z * 300.),
            Mat3::IDENTITY,
            AssetId(7),
            AssetId(1),
            None,
            None,
        );
        for (c, id) in [(&mut a, 6), (&mut b, 7)] {
            c.insert(
                point(DVec3::Z * 280.),
                Mat3::IDENTITY,
                AssetId(3),
                AssetId(1),
                None,
                Some(id),
            );
        }
        b.simplified
            .insert(7, (DVec3::Z * 270., DVec3::Z * 290., 0.75));
        let ch = compare(&a, &b, &view);
        assert_eq!(ch.events, [1, 1]);
        assert_eq!(ch.within, [1, 2]);
        assert_eq!(ch.nearest, [Some(300.), Some(60.)]);
        assert_eq!((ch.representations, ch.replacements), (2, 1));
        assert_eq!(ch.nearest_representation, Some(10.));
        assert_eq!(ch.simplified_changes, 1);
        assert_eq!(ch.nearest_simplified, Some(280.));
        assert_eq!(ch.max_visible_error_px, 1.5);
        assert_eq!(ch.surfaces_within, [1, 2]);
        let back = compare(&b, &a, &view);
        assert_eq!(back.simplified_changes, 1);
        assert_eq!(back.max_visible_error_px, 0.);

        // Pivot outside the frustum, while the elevated part reaches into view.
        let pivot = DVec3::new(300., 0., 160.);
        let sphere = DVec3::new(108., 0., 100.).extend(20.);
        b.insert(
            (pivot, sphere),
            Mat3::IDENTITY,
            AssetId(9),
            AssetId(1),
            None,
            None,
        );
        let extended = compare(&a, &b, &view);
        assert_eq!(extended.events, ch.events);
        assert_eq!(extended.surfaces_within, [2, 3]);
    }

    #[test]
    fn vertical_overhead_view_stays_finite_and_detects_visible_targets() {
        let camera = CameraSnapshot {
            world_pos: DVec3::new(0.0, 50.0, 0.0),
            target: DVec3::ZERO,
            fov_y_rad: std::f32::consts::FRAC_PI_3,
            aspect: 16.0 / 9.0,
            near: 0.1,
            width: 1920,
            height: 1080,
            hour_of_day: 12.0,
            sun_toward_sky: glam::Vec3::Y,
            moon_toward_sky: glam::Vec3::NEG_Y,
            wind_strength: 0.0,
            exposure_ev: 0.0,
            jitter_ndc: [0.0; 2],
        };
        for target in [
            DVec3::new(0.0, 0.0, 0.0),
            DVec3::new(0.0, 100.0, 0.0),
            DVec3::new(0.0, 50.0, 0.0),
        ] {
            let eye = DVec3::new(0.0, 50.0, 0.0);
            let v = View::rendered(&camera, (eye, target));
            assert!(v.forward.is_finite());
            assert!(v.right.is_finite());
            assert!(v.up.is_finite());
            assert!((v.forward.length() - 1.0).abs() < 1e-6);
            assert!((v.right.length() - 1.0).abs() < 1e-6);
            assert!((v.up.length() - 1.0).abs() < 1e-6);
        }
        let down = View::rendered(&camera, (DVec3::new(0.0, 50.0, 0.0), DVec3::ZERO));
        assert!(down.distance(DVec3::ZERO).is_some());
        assert!(down.near_surface(DVec4::new(0.0, 0.0, 0.0, 2.0)).is_some());
    }
}
