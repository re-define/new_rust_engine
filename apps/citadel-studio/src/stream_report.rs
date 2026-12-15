//! Opt-in image-independent coverage audit. Compare logical placements, even
//! when several of them now draw through one generated mesh. The frustum tests
//! the current camera against both sets, so merely panning is not a removal.
use anyhow::Result;
use engine_core::{AssetId, EntityId, EntityTags as T};
use engine_render_core::{CameraSnapshot, static_scene::StaticScene};
use engine_world::{MaterialComponent, MeshComponent, VisibilityComponent, World};
use glam::DVec3;
use std::{
    collections::HashMap,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

pub(super) struct View {
    eye: DVec3,
    forward: DVec3,
    right: DVec3,
    up: DVec3,
    tan_x: f64,
    tan_y: f64,
    near: f64,
    focal: f64,
}
impl From<&CameraSnapshot> for View {
    fn from(camera: &CameraSnapshot) -> Self {
        let forward = (camera.target - camera.world_pos).normalize();
        let right = forward.cross(DVec3::Y).normalize();
        let tan_y = f64::from(camera.fov_y_rad * 0.5).tan();
        Self {
            eye: camera.world_pos,
            forward,
            right,
            up: right.cross(forward),
            tan_x: tan_y * f64::from(camera.aspect),
            tan_y,
            near: camera.near.into(),
            focal: 0.5 * f64::from(camera.height) / tan_y,
        }
    }
}
impl View {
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
type Key = ([i64; 3], AssetId, AssetId);
#[derive(Clone, Copy)]
struct Placement {
    position: DVec3,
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
        pos: DVec3,
        mesh: AssetId,
        material: AssetId,
        entity: Option<EntityId>,
        aggregate: Option<u32>,
    ) {
        let cm = pos.to_array().map(|v| (v * 100.).round() as i64);
        let old = self.entries.insert(
            (cm, mesh, material),
            Placement {
                position: pos,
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
        world.for_each_entity(|_, origin, _, row| {
            if !row.tags.contains(T::SPATIALLY_LOADED)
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
                self.insert(
                    origin + row.transform.pos().as_dvec3(),
                    mesh.0,
                    material,
                    Some(row.id),
                    None,
                );
            }
        });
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
                    let offset = row.model_at(DVec3::ZERO).w_axis.truncate().as_dvec3();
                    self.insert(
                        page.origin + offset,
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
            let Some(d) = view.distance(p.position) else {
                continue;
            };
            let simplified = p.aggregate.and_then(|id| a.simplified.get(&id));
            if i == 0
                && let Some(&(lo, hi, error)) = simplified
            {
                let d_min = view.eye.distance(view.eye.clamp(lo, hi));
                changes.max_visible_error_px = changes
                    .max_visible_error_px
                    .max(f64::from(error) * view.focal / d_min.max(f64::EPSILON));
            }
            if let Some(other) = b.entries.get(key) {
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

pub(super) struct Report {
    out: BufWriter<File>,
    previous: Catalog,
    current: Catalog,
}
impl Report {
    pub(super) fn start(path: &Path, world: &World) -> Result<Self> {
        println!("Streaming audit enabled. Per-frame catalog scans affect wall throughput.");
        let mut out = BufWriter::new(File::create(path)?);
        writeln!(
            out,
            "frame,logical_static,coincident_keys,added,removed,within_160m,within_320m,representation_changes,entity_changes,nearest_added_m,nearest_removed_m,cold_aggregates,live_entities,committed,deferred,pending_reads,physics_cells,animation_cells,mover_cells,ai_cells,nearest_representation_m,simplified_changes,nearest_simplified_m,max_visible_error_px"
        )?;
        let mut previous = Catalog::default();
        previous.collect(world);
        Ok(Self {
            out,
            previous,
            current: Catalog::default(),
        })
    }
    pub(super) fn record(&mut self, frame: u64, world: &World, view: View) -> Result<()> {
        self.current.collect(world);
        let ch = compare(&self.previous, &self.current, &view);
        let s = world.last_streaming_stats;
        let [near_add, near_del, near_repr, near_lossy] = [
            ch.nearest[0],
            ch.nearest[1],
            ch.nearest_representation,
            ch.nearest_simplified,
        ]
        .map(|d| d.map_or_else(String::new, |v| format!("{v:.2}")));
        writeln!(
            self.out,
            "{frame},{},{},{},{},{},{},{},{},{near_add},{near_del},{},{},{},{},{},{},{},{},{},{near_repr},{},{near_lossy},{:.4}",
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
            s.physics_chunks,
            s.animation_chunks,
            s.mover_chunks,
            s.ai_chunks,
            ch.simplified_changes,
            ch.max_visible_error_px
        )?;
        std::mem::swap(&mut self.previous, &mut self.current);
        Ok(())
    }
    pub(super) fn finish(mut self) -> Result<()> {
        self.out.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                DVec3::Z * 10.,
                AssetId(4),
                AssetId(1),
                None,
                (i == 2).then_some(5),
            );
            c.insert(
                DVec3::Z * 20.,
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
            a.insert(p, AssetId(4), AssetId(1), None, None);
        }
        b.insert(DVec3::Z * 300., AssetId(7), AssetId(1), None, None);
        for (c, id) in [(&mut a, 6), (&mut b, 7)] {
            c.insert(DVec3::Z * 280., AssetId(3), AssetId(1), None, Some(id));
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
        let back = compare(&b, &a, &view);
        assert_eq!(back.simplified_changes, 1);
        assert_eq!(back.max_visible_error_px, 0.);
    }
}
