//! Opt-in image-independent coverage audit. Compare logical placements, even
//! when several of them now draw through one generated mesh. The frustum tests
//! the current camera against both sets, so merely panning is not a removal.

mod catalog;
#[cfg(test)]
mod tests;

use anyhow::Result;
use catalog::{Catalog, compare};
use engine_render_api::CameraSnapshot;
use engine_world::World;
use glam::{DVec3, DVec4};
use std::{
    fmt,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

struct OptF64(Option<f64>);
impl fmt::Display for OptF64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(v) = self.0 {
            write!(f, "{v:.2}")?;
        }
        Ok(())
    }
}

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
        .map(OptF64);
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
