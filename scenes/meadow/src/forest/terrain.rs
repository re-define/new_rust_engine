//! A continuous height field shared by the ground, roots and understorey.
use super::CELL;
use crate::assets::MeshAcc;
use engine_sim::authoring::{MeshAsset, MeshFlags, smoothstep};
use glam::{IVec3, Vec3};

const STEP: f32 = 4.;
const SIDE: u32 = (CELL / STEP) as u32;

fn bend(z: f32) -> f32 {
    3.1 * (0.143 * z).sin() + 1.85 * (0.067 * z).sin()
}

pub(super) fn trail(z: f32) -> f32 {
    let z0 = (z / STEP).floor() * STEP;
    bend(z0) + (bend(z0 + STEP) - bend(z0)) * ((z - z0) / STEP)
}

fn elevation(x: f32, z: f32) -> f32 {
    let valley = smoothstep((x.abs() - 4.0) / 22.);
    let hill = smoothstep((x.hypot(z) - 30.) / 125.);
    let ridge = 26.
        + 15. * (x * 0.021 - z * 0.029).cos()
        + 9. * (x * 0.052 + z * 0.012).sin()
        + 6. * (z * 0.058).cos();
    let hummocks = 1.15 * (0.17 * x + 0.09 * z).sin()
        + 0.65 * (0.33 * z - 0.18 * x).cos()
        + 0.24 * (0.54 * z + 0.4 * x).cos();
    hill * ridge
        + valley * (1.35 + hummocks)
        + 0.42 * (z * 0.153).sin()
        + 0.09 * (x * 0.37 + z * 0.45).sin()
}

// Use the rendered triangle, including on steep slopes and at negative coordinates.
pub(super) fn ground(x: f32, z: f32) -> Vec3 {
    sample(x, z).0
}

pub(super) fn sample(x: f32, z: f32) -> (Vec3, Vec3) {
    let x0 = (x / STEP).floor() * STEP;
    let z0 = (z / STEP).floor() * STEP;
    let u = (x - x0) / STEP;
    let v = (z - z0) / STEP;
    let b = elevation(x0 + STEP, z0);
    let c = elevation(x0, z0 + STEP);
    let (y, normal) = if u + v < 1. {
        let a = elevation(x0, z0);
        (
            a * (1. - u - v) + b * u + c * v,
            Vec3::new(a - b, STEP, a - c),
        )
    } else {
        let d = elevation(x0 + STEP, z0 + STEP);
        (
            d * (u + v - 1.) + b * (1. - v) + c * (1. - u),
            Vec3::new(c - d, STEP, b - d),
        )
    };
    (Vec3::new(x, y, z), normal.normalize())
}

// Only the central strip of the seamless moss texture contains a footpath.
// Mirror the outer eight metres to keep that path unique across the valley.
fn floor_uv(x: f32, z: f32) -> [f32; 2] {
    let lateral = if x.abs() <= 8. {
        x - bend(z)
    } else if x.abs() <= 16. {
        x - bend(z) * (2. - x.abs() / 8.)
    } else {
        x.signum() * (8. + (x.abs().rem_euclid(16.) - 8.).abs())
    };
    [0.5 + lateral / 32., z / 32.]
}

pub(super) fn tile(cell: IVec3) -> MeshAsset {
    let mut acc = MeshAcc::default();
    let stride = SIDE + 1;
    for row in 0..=SIDE {
        for col in 0..=SIDE {
            let dx = col as f32 * STEP;
            let dz = row as f32 * STEP;
            let x = cell.x as f32 * CELL + dx;
            let z = cell.z as f32 * CELL + dz;
            let n = Vec3::new(
                elevation(x - STEP, z) - elevation(x + STEP, z),
                2. * STEP,
                elevation(x, z - STEP) - elevation(x, z + STEP),
            );
            acc.pos.push([dx, elevation(x, z), dz]);
            acc.nrm.push(n.normalize().to_array());
            acc.uvs.push(floor_uv(x, z));
            if row < SIDE && col < SIDE {
                let i = row * stride + col;
                acc.idx
                    .extend([i, i + stride, i + 1, i + 1, i + stride, i + stride + 1]);
            }
        }
    }
    let mut mesh = acc.finish(&format!("Forest floor {} {}", cell.x, cell.z));
    // Fixed resolution keeps the borders of independently streamed tiles identical.
    mesh.flags = MeshFlags::RELEASE_CPU_AFTER_UPLOAD;
    mesh
}
