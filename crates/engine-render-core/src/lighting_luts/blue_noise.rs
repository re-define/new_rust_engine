//! A periodic 2D vector mask for screen sampling. Each texel starts with a
//! digitally shifted (0,6,2) Sobol net. Only swap samples of the same texel
//! within aligned octets, preserving the strata both at 8 and at 64 frames.
use crate::layout::{NOISE_ATLAS_SIDE, NOISE_FRAMES_PER_ROW, NOISE_TILE_SIDE};

const SIDE: usize = NOISE_TILE_SIDE as usize;
const ROW: usize = NOISE_FRAMES_PER_ROW as usize;
const FRAMES: usize = ROW * ROW;
const PIXELS: usize = SIDE * SIDE;
const _: () = assert!(FRAMES == 64 && SIDE.is_power_of_two());
type Point = [u8; 2];

fn random(state: &mut u32) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state as usize
}

fn initial(frame: usize, scramble: usize, jitter: usize) -> Point {
    let x = frame as u8;
    let mut y = x;
    y ^= y >> 4;
    y ^= (y >> 2) & 0x33;
    y ^= (y >> 1) & 0x55;
    // Jitter only the two low bits inside each of the 64 axis strata.
    let offset = (scramble ^ (jitter & 0x0303)) as u16;
    (u16::from_le_bytes([x.reverse_bits(), y.reverse_bits()]) ^ offset).to_le_bytes()
}

// Distance between samples in the unit square. Penalize clustering on
// either individual axis as well as clustering of the full 2D vector.
fn similarity_table() -> Vec<i16> {
    let kernel: [f64; 256] = std::array::from_fn(|i| {
        let d = i as f64 / (256. * 0.12);
        (-0.5 * d * d).exp()
    });
    kernel
        .iter()
        .flat_map(|&v| {
            kernel
                .iter()
                .map(move |&u| ((u + v + u * v) * 512.).round() as i16)
        })
        .collect()
}

fn spatial_neighbors(pixel: usize) -> Vec<(usize, i32)> {
    let mut neighbors = Vec::new();
    for y in -3i32..=3 {
        for x in -3i32..=3 {
            let d = x * x + y * y;
            if d == 0 || d > 10 {
                continue;
            }
            let wrap = |i: usize, delta: i32| i.wrapping_add_signed(delta as isize) % SIDE;
            let p = wrap(pixel % SIDE, x) + wrap(pixel / SIDE, y) * SIDE;
            neighbors.push((
                p,
                (256. * (-0.5 * f64::from(d) / (1.4 * 1.4)).exp()).round() as i32,
            ));
        }
    }
    neighbors
}

fn temporal_neighbors(frame: usize) -> Vec<(usize, i32)> {
    (-12i32..=12)
        .filter(|&i| i != 0)
        .map(|i| {
            let other = frame.wrapping_add_signed(i as isize) % FRAMES;
            let w = (512. * (-0.5 * f64::from(i * i) / 25.).exp()).round() as i32;
            (other * PIXELS, w)
        })
        .collect()
}

fn mask(mut rng: u32) -> Vec<Point> {
    let mut points = vec![[0u8; 2]; PIXELS * FRAMES];
    for p in 0..PIXELS {
        let scramble = random(&mut rng);
        for frame in 0..FRAMES {
            points[p + frame * PIXELS] = initial(frame, scramble, random(&mut rng));
        }
    }
    let spatial: Vec<_> = (0..PIXELS).map(spatial_neighbors).collect();
    let temporal: Vec<_> = (0..FRAMES).map(temporal_neighbors).collect();
    let weights = similarity_table();
    for _ in 0..8 * points.len() {
        let i = random(&mut rng) % points.len();
        let p = i % PIXELS;
        let f = i / PIXELS;
        let g = (f & !7) | (random(&mut rng) & 7);
        if f == g {
            continue;
        }
        let j = g * PIXELS + p;
        let (a, b) = (points[i], points[j]);
        let cost = |q: Point, v: Point| {
            let key = u16::from_le_bytes([q[0].abs_diff(v[0]), q[1].abs_diff(v[1])]);
            i32::from(weights[usize::from(key)])
        };
        let change = |q| cost(q, b) - cost(q, a);
        // Spatial neighbors are in the same frame. Temporal neighbors
        // share the pixel. The mutual cost of a and b never changes.
        let mut delta = 0;
        for &(q, w) in &spatial[p] {
            delta += w * (change(points[f * PIXELS + q]) - change(points[g * PIXELS + q]));
        }
        for &(base, w) in &temporal[f] {
            if base + p != j {
                delta += w * change(points[base + p]);
            }
        }
        for &(base, w) in &temporal[g] {
            if base + p != i {
                delta -= w * change(points[base + p]);
            }
        }
        if delta < 0 {
            points.swap(i, j);
        }
    }
    points
}

// RG is the vector sequence. BA is an independent scalar sequence with
// jitter inside each rank. Keeping the streams separate avoids correlating
// emitter choice with the position selected on that emitter.
pub fn bake() -> Vec<u8> {
    let (vector, scalar) = std::thread::scope(|scope| {
        let v = scope.spawn(|| mask(0x0258_b63b));
        let scalar = mask(0xc4ae_6d23);
        (v.join().expect("vector mask"), scalar)
    });
    let mut bytes = Vec::with_capacity(4 * NOISE_ATLAS_SIDE.pow(2) as usize);
    let mut jitter = 0x6574_5491;
    for strip in 0..ROW {
        for row in 0..SIDE {
            for col in 0..ROW {
                let start = (strip * ROW + col) * PIXELS + row * SIDE;
                for i in start..start + SIDE {
                    let [u, v] = vector[i];
                    bytes.extend_from_slice(&[u, v, scalar[i][0], random(&mut jitter) as u8]);
                }
            }
        }
    }
    bytes
}
