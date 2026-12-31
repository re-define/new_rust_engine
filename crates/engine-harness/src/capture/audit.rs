//! Pair the strongest brightness reversal with visibility from the same three submissions.
//! A compacted draw slot is not a persistent surface ID. Only compare geometry classes and Z.
use anyhow::{Context, Result, ensure};
use std::{
    io::{BufWriter, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Kind {
    #[default]
    Sky,
    Mesh,
    Cluster,
    Brick,
}
#[derive(Clone, Copy, Default)]
struct Sample {
    luma: f32,
    reverse_z: f32,
    kind: Kind,
}
impl Sample {
    fn new(rgba: &[u8], vis: u64) -> Self {
        let reverse_z = f32::from_bits((vis >> 32) as u32);
        let kind = if reverse_z > 0. {
            match (vis as u32) >> 30 {
                0 => Kind::Cluster,
                1 => Kind::Brick,
                _ => Kind::Mesh,
            }
        } else {
            Kind::Sky
        };
        Self {
            luma: super::luma(rgba) as f32,
            reverse_z,
            kind,
        }
    }
}

/// Constant space per pixel, independent of capture duration.
#[derive(Clone, Copy, Default)]
struct Track {
    previous: [Sample; 2],
    triplet: [Sample; 3],
    peak: f32,
    end: u32,
}

// The fixed projection can alternate between adjacent f32 results for
// the same cluster. Never discard a transition to or from clear depth.
pub(super) const DEPTH_ROUNDING_ULPS: u32 = 1;

/// Screen-space statistics over the same RGBA and visibility readback used
/// for the peak triplets. Ignore compacted draw IDs when comparing depth.
#[derive(Debug)]
pub(super) struct FrameStats {
    pub mean: f64,
    pub contrast: f64,
    pub mean_delta: f64,
    pub geometry_fraction: f64,
    pub depth_bit_change_fraction: f64,
    pub depth_change_fraction: f64,
}

#[derive(Debug, Default)]
pub(super) struct Flicker {
    pub changes: usize,
    pub severe: usize,
    pub crossed: usize,
    pub peak: f32,
    pub peak_pixel: [u32; 2],
    pub peak_end: u32,
}

impl Track {
    fn add(&mut self, frame: u32, c: Sample) {
        let [a, b] = self.previous;
        let left = b.luma - a.luma;
        let right = c.luma - b.luma;
        let amplitude = left.abs().min(right.abs());
        if frame >= 2 && left * right < 0. && amplitude > self.peak {
            self.triplet = [a, b, c];
            self.peak = amplitude;
            self.end = frame;
        }
        self.previous = [b, c];
    }
    fn overlay(&self) -> [u8; 4] {
        if self.peak > 6. {
            [255, ((self.peak * 6.) as u8).saturating_sub(80), 0, 255]
        } else {
            let base = (self.previous[1].luma * 0.25) as u8;
            [base, base, base, 255]
        }
    }
}

// A reconstructed image can be larger than the visibility buffer. Map output
// pixel centers to the nearest input texel. This is evidence, not a claim that
// the reconstruction kernel only used this one sample.
fn input_pixel([x, y]: [u32; 2], output: [u32; 2], input: [u32; 2]) -> [u32; 2] {
    let map = |v: u32, axis: usize| {
        (((2 * v + 1) as u64 * input[axis] as u64) / (2 * output[axis]) as u64) as u32
    };
    [map(x, 0), map(y, 1)]
}

pub(super) struct Audit {
    output: [u32; 2],
    input: [u32; 2],
    near: f32,
    tracks: Vec<Track>,
}
impl Audit {
    pub fn new(output: [u32; 2], input: [u32; 2], near: f32) -> Result<Self> {
        for [w, h] in [output, input] {
            ensure!(
                w > 0 && h > 0 && w.checked_mul(h).and_then(|n| n.checked_mul(4)).is_some(),
                "invalid audit extent {w}x{h}"
            );
        }
        let pixels = (output[0] * output[1]) as usize;
        let mut tracks = Vec::new();
        tracks
            .try_reserve_exact(pixels)
            .context("allocating audit pixel history")?;
        tracks.resize(pixels, Track::default());
        Ok(Self {
            output,
            input,
            near,
            tracks,
        })
    }
    pub fn add(&mut self, frame: u32, rgba: &[u8], visibility: &[u64]) -> Result<FrameStats> {
        ensure!(
            visibility.len() == self.input[0] as usize * self.input[1] as usize
                && rgba.len() == self.tracks.len() * 4,
            "audit readback size mismatch, expected {:?} visibility and {:?} color",
            self.input,
            self.output
        );
        let (mut sum, mut squares, mut delta) = (0., 0., 0.);
        let (mut geometry, mut raw_changes, mut depth_changes) = (0, 0, 0);
        for (i, (track, rgb)) in self
            .tracks
            .iter_mut()
            .zip(rgba.as_chunks::<4>().0)
            .enumerate()
        {
            let j = if self.output == self.input {
                i
            } else {
                let [x, y] = input_pixel(
                    [i as u32 % self.output[0], i as u32 / self.output[0]],
                    self.output,
                    self.input,
                );
                (y * self.input[0] + x) as usize
            };
            let current = Sample::new(rgb, visibility[j]);
            // Vis64 uses unsigned max. Only +0 (clear) and positive,
            // finite reverse-Z through the near plane have valid keys.
            ensure!(
                current.reverse_z.to_bits() <= 1f32.to_bits(),
                "invalid reverse-Z {} at visibility pixel {j} in sample {frame}",
                current.reverse_z
            );
            let luma = f64::from(current.luma);
            sum += luma;
            squares += luma * luma;
            geometry += usize::from(current.reverse_z > 0.);
            if frame != 0 {
                let last = track.previous[1];
                delta += (luma - f64::from(last.luma)).abs();
                let ulps = current
                    .reverse_z
                    .to_bits()
                    .abs_diff(last.reverse_z.to_bits());
                raw_changes += usize::from(ulps != 0);
                let silhouette = (current.reverse_z > 0.) != (last.reverse_z > 0.);
                depth_changes += usize::from(silhouette || ulps > DEPTH_ROUNDING_ULPS);
            }
            track.add(frame, current);
        }
        let n = self.tracks.len() as f64;
        let mean = sum / n;
        Ok(FrameStats {
            mean,
            contrast: (squares / n - mean * mean).max(0.).sqrt(),
            mean_delta: delta / n,
            geometry_fraction: geometry as f64 / n,
            depth_bit_change_fraction: raw_changes as f64 / n,
            depth_change_fraction: depth_changes as f64 / n,
        })
    }
    pub fn flicker(&self) -> Flicker {
        let mut stats = Flicker::default();
        let width = self.output[0];
        for (pixel, t) in self.tracks.iter().enumerate() {
            if t.peak > stats.peak {
                stats.peak = t.peak;
                stats.peak_pixel = [pixel as u32 % width, pixel as u32 / width];
                stats.peak_end = t.end;
            }
            stats.changes += usize::from(t.peak > 8.);
            if t.peak > 22. {
                stats.severe += 1;
                stats.crossed += usize::from(t.triplet.iter().any(|s| s.kind != t.triplet[0].kind));
            }
        }
        stats
    }
    pub fn save(
        &self,
        path: &Path,
        label: &str,
        files: &super::outputs::Evidence,
    ) -> Result<Flicker> {
        let [w, h] = self.output;
        let mut csv = BufWriter::new(std::fs::File::create(path.join(&files.visibility))?);
        writeln!(
            csv,
            "x,y,input_x,input_y,peak,frame,luma,geometry,reverse_z,view_depth_m"
        )?;
        let mut heat = Vec::with_capacity(self.tracks.len() * 4);
        for (p, t) in self.tracks.iter().enumerate() {
            heat.extend_from_slice(&t.overlay());
            if t.peak <= 8. {
                continue;
            }
            let [x, y] = [p as u32 % w, p as u32 / w];
            let [u, v] = input_pixel([x, y], self.output, self.input);
            for (frame, s) in (t.end - 2..=t.end).zip(t.triplet) {
                let depth = if s.reverse_z > 0. {
                    self.near / s.reverse_z
                } else {
                    f32::INFINITY
                };
                writeln!(
                    csv,
                    "{x},{y},{u},{v},{:.3},{frame},{:.3},{:?},{},{depth}",
                    t.peak, s.luma, s.kind, s.reverse_z
                )?;
            }
        }
        csv.flush()?;
        let stats = self.flicker();
        let Flicker {
            changes,
            severe,
            crossed,
            peak,
            ..
        } = stats;
        let scale = 100. / self.tracks.len() as f32;
        println!(
            "==> [{label}] Oscillating >8/255: {:.2}% ({changes} px) | Severe >22/255: {:.2}% ({severe} px) | Peak osc: {peak:.1}/255 | Severe with geometry class changes: {crossed}",
            changes as f32 * scale,
            severe as f32 * scale
        );
        image::save_buffer(
            path.join(&files.heatmap),
            &heat,
            w,
            h,
            image::ColorType::Rgba8,
        )?;
        Ok(stats)
    }
}

pub fn oscillation(frames: &[Vec<u8>], pixel: usize) -> (f32, f32) {
    let mut t = Track::default();
    for (i, fr) in frames.iter().enumerate() {
        t.add(i as u32, Sample::new(&fr[4 * pixel..], 0));
    }
    (t.peak, t.previous[1].luma)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audit_matches_only_the_peak_triplet_and_ignores_slot_churn() {
        let vis = |z: f32, kind: u32| ((z.to_bits() as u64) << 32) | ((kind as u64) << 30) | 7;
        let mut t = Track::default();
        for (i, (value, kind)) in [(5, 2), (150, 3), (230, 3), (50, 0), (250, 2), (251, 1)]
            .into_iter()
            .enumerate()
        {
            t.add(i as u32, Sample::new(&[value; 4], vis(0.02, kind)));
        }
        assert_eq!(t.end, 4);
        assert!((t.peak - 180.).abs() < 0.01);
        assert_eq!(
            t.triplet.map(|s| s.kind),
            [Kind::Mesh, Kind::Cluster, Kind::Mesh]
        );
        assert_eq!(Sample::new(&[20; 4], 0).kind, Kind::Sky);
        assert_eq!(input_pixel([8, 4], [9, 5], [5, 3]), [4, 2]);
        assert_eq!(
            oscillation(&[vec![0; 4], vec![255; 4], vec![255; 4]], 0).0,
            0.
        );
    }
}
