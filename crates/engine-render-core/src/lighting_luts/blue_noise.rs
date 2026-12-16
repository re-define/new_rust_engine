//! Progressive void-and-cluster rank masks. No file or random engine state.
//! Wrap the stencil so that sampling across a tile boundary is continuous.
use std::sync::OnceLock;

pub(crate) const SIDE: usize = 32;
const N: usize = SIDE * SIDE;
const DENSITY: usize = N / 10;

#[derive(Clone)]
struct Field {
    occupied: [bool; N],
    energy: [i32; N],
    order: [usize; N],
}
impl Field {
    fn new(mut seed: u32) -> Self {
        let mut order = std::array::from_fn(|i| i);
        for i in (1..N).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            order.swap(i, seed as usize % (i + 1));
        }
        let mut field = Self {
            occupied: [false; N],
            energy: [0; N],
            order,
        };
        for &i in &order[..DENSITY] {
            field.set(i, true);
        }
        field
    }
    fn set(&mut self, i: usize, on: bool) {
        debug_assert_ne!(self.occupied[i], on);
        self.occupied[i] = on;
        let delta = if on { 1 } else { -1 };
        // Separable discrete Gaussian, sigma approximately 1.5 pixels.
        const K: [i32; 11] = [1, 7, 35, 105, 205, 256, 205, 105, 35, 7, 1];
        for (y, ky) in K.iter().enumerate() {
            let row = (i / SIDE + y + SIDE - 5) % SIDE;
            for (x, kx) in K.iter().enumerate() {
                let col = (i + x + SIDE - 5) % SIDE;
                self.energy[row * SIDE + col] += delta * kx * ky;
            }
        }
    }
    fn extreme(&self, occupied: bool) -> usize {
        let mut index = 0;
        let mut best = i32::MIN;
        for &i in &self.order {
            let score = if occupied {
                self.energy[i]
            } else {
                -self.energy[i]
            };
            if self.occupied[i] == occupied && score > best {
                best = score;
                index = i;
            }
        }
        index
    }
    fn ranks(mut self) -> [u8; N] {
        let mut result = [0; N];
        // Stop exchanging dots when the move no longer reduces pair energy.
        for _ in 0..N {
            let a = self.extreme(true);
            self.set(a, false);
            let b = self.extreme(false);
            if self.energy[a] <= self.energy[b] {
                self.set(a, true);
                break;
            }
            self.set(b, true);
        }
        let mut sparse = self.clone();
        for r in (0..DENSITY).rev() {
            let i = sparse.extreme(true);
            sparse.set(i, false);
            result[i] = (r * 256 / N) as u8;
        }
        // On a torus the complement has energy constant - E. Its
        // tightest cluster is exactly the largest void of this field.
        for r in DENSITY..N {
            let i = self.extreme(false);
            self.set(i, true);
            result[i] = (r * 256 / N) as u8;
        }
        result
    }
}

/// Four decorrelated scalar ranks. Share the CPU bake across GPU scenes.
pub(crate) fn rgba() -> &'static [u8] {
    static TILE: OnceLock<Vec<u8>> = OnceLock::new();
    TILE.get_or_init(|| {
        let channels =
            [0x3549deaf, 0xe49b29c3, 0x6b6b866d, 0x298bfd81].map(|seed| Field::new(seed).ranks());
        (0..N)
            .flat_map(|i| channels.each_ref().map(|c| c[i]))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blue_noise_is_uniform_and_suppresses_low_frequencies() {
        let tile = rgba();
        for channel in 0..4 {
            let mut counts = [0; 256];
            let v: [f64; N] = std::array::from_fn(|i| {
                let rank = tile[4 * i + channel];
                counts[rank as usize] += 1;
                f64::from(rank) - 127.5
            });
            assert_eq!(counts, [N / 256; 256]);
            let power = v.iter().map(|x| x * x).sum::<f64>();
            for f in [[1, 0], [0, 1], [1, 1], [2, 1], [1, 2], [0, 3], [3, 0]] {
                let (mut real, mut imaginary) = (0., 0.);
                for (i, x) in v.iter().enumerate() {
                    let phase = (i % SIDE) * f[0] + (i / SIDE) * f[1];
                    let (s, c) = (std::f64::consts::TAU * phase as f64 / SIDE as f64).sin_cos();
                    real += c * x;
                    imaginary += s * x;
                }
                let ratio = (real * real + imaginary * imaginary) / power;
                assert!(
                    ratio < 0.1,
                    "channel {channel}, bin {f:?}, relative power {ratio}"
                );
            }
        }
    }
}
