//! Procedural glowing plasma greatsword hilt and blade meshes.

use engine_sim::authoring::{MeshAsset, MeshCpuRetention, MeshFlags};
use glam::Vec3;

#[derive(Default)]
struct MeshBuilder {
    pos: Vec<[f32; 3]>,
    nrm: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    idx: Vec<u32>,
}

impl MeshBuilder {
    fn push_quad(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3) {
        let n = (b - a).cross(c - a).normalize_or(Vec3::Y);
        let base = self.pos.len() as u32;
        for (i, p) in [a, b, c, d].into_iter().enumerate() {
            self.pos.push(p.to_array());
            self.nrm.push(n.to_array());
            self.uvs.push(match i {
                0 => [0.0, 0.0],
                1 => [1.0, 0.0],
                2 => [1.0, 1.0],
                _ => [0.0, 1.0],
            });
        }
        self.idx
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    fn push_box(&mut self, min: Vec3, max: Vec3) {
        let (x0, y0, z0) = (min.x, min.y, min.z);
        let (x1, y1, z1) = (max.x, max.y, max.z);
        let v = Vec3::new;
        self.push_quad(v(x0, y0, z1), v(x1, y0, z1), v(x1, y1, z1), v(x0, y1, z1));
        self.push_quad(v(x1, y0, z0), v(x0, y0, z0), v(x0, y1, z0), v(x1, y1, z0));
        self.push_quad(v(x1, y0, z1), v(x1, y0, z0), v(x1, y1, z0), v(x1, y1, z1));
        self.push_quad(v(x0, y0, z0), v(x0, y0, z1), v(x0, y1, z1), v(x0, y1, z0));
        self.push_quad(v(x0, y1, z1), v(x1, y1, z1), v(x1, y1, z0), v(x0, y1, z0));
        self.push_quad(v(x0, y0, z0), v(x1, y0, z0), v(x1, y0, z1), v(x0, y0, z1));
    }

    fn finish(self, name: &str, bounds_radius: f32) -> MeshAsset {
        let mut mesh = MeshAsset {
            name: name.into(),
            positions: self.pos,
            normals: self.nrm,
            uvs: self.uvs,
            joints: Vec::new(),
            weights: Vec::new(),
            indices: self.idx,
            bounds_center: [0.0; 3],
            bounds_radius,
            flags: MeshFlags::DAG_ELIGIBLE,
            bake_surface: None,
        };
        mesh.compute_bounds();
        mesh.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
        mesh
    }
}

pub(super) fn build_sword_hilt_mesh() -> MeshAsset {
    let mut mb = MeshBuilder::default();
    // Grip handle along Z (-0.24 .. +0.06)
    mb.push_box(
        Vec3::new(-0.022, -0.022, -0.24),
        Vec3::new(0.022, 0.022, 0.06),
    );
    // Pommel cap
    mb.push_box(
        Vec3::new(-0.032, -0.032, -0.28),
        Vec3::new(0.032, 0.032, -0.23),
    );
    // Angular cyber crossguard
    mb.push_box(Vec3::new(-0.032, -0.13, 0.05), Vec3::new(0.032, 0.13, 0.12));
    // Dark metallic spine running partway up the blade
    mb.push_box(
        Vec3::new(-0.015, -0.028, 0.11),
        Vec3::new(0.015, 0.028, 0.95),
    );
    mb.finish("CyberBlade_Hilt", 1.0)
}

pub(super) fn build_sword_blade_mesh(length: f32) -> MeshAsset {
    // Sleek diamond-section glowing plasma blade extending along +Z (0.11 .. length)
    let mut mb = MeshBuilder::default();
    let z0 = 0.11;
    let z_mid = length * 0.82;
    let z_tip = length;
    let hw = 0.020; // half thickness X
    let hh = 0.056; // half blade width Y
    let hh_mid = 0.044;

    let r0 = [
        Vec3::new(0.0, hh, z0),
        Vec3::new(hw, 0.0, z0),
        Vec3::new(0.0, -hh, z0),
        Vec3::new(-hw, 0.0, z0),
    ];
    let r1 = [
        Vec3::new(0.0, hh_mid, z_mid),
        Vec3::new(hw * 0.85, 0.0, z_mid),
        Vec3::new(0.0, -hh_mid, z_mid),
        Vec3::new(-hw * 0.85, 0.0, z_mid),
    ];
    let tip = Vec3::new(0.0, 0.012, z_tip);
    for i in 0..4 {
        let j = (i + 1) % 4;
        mb.push_quad(r0[i], r0[j], r1[j], r1[i]);
        // Tapered diamond tip triangle
        let a = r1[i];
        let b = r1[j];
        let n = (b - a).cross(tip - a).normalize_or(Vec3::Y);
        let base = mb.pos.len() as u32;
        for p in [a, b, tip] {
            mb.pos.push(p.to_array());
            mb.nrm.push(n.to_array());
            mb.uvs.push([0.5, 1.0]);
        }
        mb.idx.extend_from_slice(&[base, base + 1, base + 2]);
    }
    mb.finish("CyberBlade_Plasma", length)
}
