//! Pair the strongest brightness reversal with visibility from the same three submissions.
//! A compacted draw slot is not a persistent surface ID. Only compare geometry classes and Z.
use anyhow::{Result, ensure};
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
            luma: 0.2126 * rgba[0] as f32 + 0.7152 * rgba[1] as f32 + 0.0722 * rgba[2] as f32,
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
    pub fn new(output: [u32; 2], input: [u32; 2], near: f32) -> Self {
        Self {
            output,
            input,
            near,
            tracks: vec![Track::default(); output[0] as usize * output[1] as usize],
        }
    }
    pub fn add(&mut self, frame: u32, rgba: &[u8], visibility: &[u64]) -> Result<()> {
        ensure!(
            visibility.len() == self.input[0] as usize * self.input[1] as usize
                && rgba.len() == self.tracks.len() * 4,
            "audit readback size mismatch, expected {:?} visibility and {:?} color",
            self.input,
            self.output
        );
        for (i, (track, rgb)) in self.tracks.iter_mut().zip(rgba.chunks_exact(4)).enumerate() {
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
            track.add(frame, Sample::new(rgb, visibility[j]));
        }
        Ok(())
    }
    pub fn save(&self, path: &Path, label: &str) -> Result<()> {
        let [w, h] = self.output;
        let mut csv = BufWriter::new(std::fs::File::create(
            path.join(format!("visibility_{label}.csv")),
        )?);
        writeln!(
            csv,
            "x,y,input_x,input_y,peak,frame,luma,geometry,reverse_z,view_depth_m"
        )?;
        let mut heat = Vec::with_capacity(self.tracks.len() * 4);
        let (mut changes, mut severe, mut crossed, mut peak) = (0, 0, 0, 0f32);
        for (p, t) in self.tracks.iter().enumerate() {
            peak = peak.max(t.peak);
            heat.extend_from_slice(&t.overlay());
            if t.peak <= 8. {
                continue;
            }
            changes += 1;
            let [x, y] = [p as u32 % w, p as u32 / w];
            let [u, v] = input_pixel([x, y], self.output, self.input);
            if t.peak > 22. {
                severe += 1;
                crossed += usize::from(t.triplet.iter().any(|s| s.kind != t.triplet[0].kind));
            }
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
        let scale = 100. / self.tracks.len() as f32;
        println!(
            "==> [{label}] Oscillating >8/255: {:.2}% ({changes} px) | Severe >22/255: {:.2}% ({severe} px) | Peak osc: {peak:.1}/255 | Severe with geometry class changes: {crossed}",
            changes as f32 * scale,
            severe as f32 * scale
        );
        image::save_buffer(
            path.join(format!("heatmap_{label}.png")),
            &heat,
            w,
            h,
            image::ColorType::Rgba8,
        )?;
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn oscillation(frames: &[Vec<u8>], pixel: usize) -> (f32, f32) {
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
