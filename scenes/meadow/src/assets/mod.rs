//! Procedural stylized 3D architecture, unified-normal foliage, meadow grass, and narrative props
//! faithfully recreating the Diving Bell Meadow scene from `BV1FHCczFEpZ`.

mod diving_bell;
mod foliage;
mod props;
pub(crate) use props::clothesline_point;

use engine_sim::authoring::{MeshAsset, MeshCpuRetention, MeshFlags};
use glam::Vec3;
use std::f32::consts::{PI, TAU};

pub use diving_bell::build_diving_bell_hull_mesh;
pub(crate) use diving_bell::{build_buried_hatch_mesh, build_diving_bell_glass_and_cavity_mesh};
pub use foliage::{
    build_canopy_branches_mesh, build_canopy_leaf_stages, build_grass_tuft_mesh,
    build_stylized_bush_meshes, build_wildflower_cluster_mesh,
};
pub(crate) use props::build_stylized_boulder_mesh;
pub use props::{
    build_character_guncase_mesh, build_clothesline_pole_and_rope_mesh, build_fence_segment_meshes,
    build_garment_mesh, build_sign_plate_mesh, build_sign_post_mesh,
    build_winter_snowman_and_backpack_meshes,
};

#[derive(Default)]
pub(super) struct MeshAcc {
    pub(super) pos: Vec<[f32; 3]>,
    pub(super) nrm: Vec<[f32; 3]>,
    pub(super) uvs: Vec<[f32; 2]>,
    pub(super) idx: Vec<u32>,
}

impl MeshAcc {
    pub(super) fn push_tri(&mut self, pts: [Vec3; 3], nrms: [Vec3; 3], uvs: [[f32; 2]; 3]) {
        let base = self.pos.len() as u32;
        for ((p, n), uv) in pts.into_iter().zip(nrms).zip(uvs) {
            self.pos.push(p.to_array());
            self.nrm.push(n.normalize_or(Vec3::Y).to_array());
            self.uvs.push(uv);
        }
        self.idx.extend_from_slice(&[base, base + 1, base + 2]);
    }

    pub(super) fn push_quad(
        &mut self,
        a: Vec3,
        b: Vec3,
        c: Vec3,
        d: Vec3,
        uv0: [f32; 2],
        uv1: [f32; 2],
    ) {
        let n = (b - a).cross(c - a).normalize_or(Vec3::Y);
        let base = self.pos.len() as u32;
        let coords = [
            (a, [uv0[0], uv0[1]]),
            (b, [uv1[0], uv0[1]]),
            (c, [uv1[0], uv1[1]]),
            (d, [uv0[0], uv1[1]]),
        ];
        for (p, uv) in coords {
            self.pos.push(p.to_array());
            self.nrm.push(n.to_array());
            self.uvs.push(uv);
        }
        self.idx
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    pub(super) fn push_box(&mut self, min: Vec3, max: Vec3) {
        let (x0, y0, z0) = (min.x, min.y, min.z);
        let (x1, y1, z1) = (max.x, max.y, max.z);
        let v = Vec3::new;
        let u0 = [0.0, 0.0];
        let u1 = [1.0, 1.0];
        self.push_quad(
            v(x0, y0, z1),
            v(x1, y0, z1),
            v(x1, y1, z1),
            v(x0, y1, z1),
            u0,
            u1,
        );
        self.push_quad(
            v(x1, y0, z0),
            v(x0, y0, z0),
            v(x0, y1, z0),
            v(x1, y1, z0),
            u0,
            u1,
        );
        self.push_quad(
            v(x1, y0, z1),
            v(x1, y0, z0),
            v(x1, y1, z0),
            v(x1, y1, z1),
            u0,
            u1,
        );
        self.push_quad(
            v(x0, y0, z0),
            v(x0, y0, z1),
            v(x0, y1, z1),
            v(x0, y1, z0),
            u0,
            u1,
        );
        self.push_quad(
            v(x0, y1, z1),
            v(x1, y1, z1),
            v(x1, y1, z0),
            v(x0, y1, z0),
            u0,
            u1,
        );
        self.push_quad(
            v(x0, y0, z0),
            v(x1, y0, z0),
            v(x1, y0, z1),
            v(x0, y0, z1),
            u0,
            u1,
        );
    }

    pub(super) fn push_cylinder(&mut self, p0: Vec3, p1: Vec3, r0: f32, r1: f32, segs: u32) {
        let axis = p1 - p0;
        let len = axis.length();
        if len < 1e-5 {
            return;
        }
        let dir = axis / len;
        let up = if dir.y.abs() > 0.92 { Vec3::X } else { Vec3::Y };
        let t1 = dir.cross(up).normalize();
        let t2 = dir.cross(t1).normalize();
        let base = self.pos.len() as u32;
        for i in 0..=segs {
            let u = i as f32 / segs as f32;
            let (s, c) = (u * TAU).sin_cos();
            let radial = t1 * c + t2 * s;
            let v0 = p0 + radial * r0;
            let v1 = p1 + radial * r1;
            self.pos.push(v0.to_array());
            self.nrm.push(radial.to_array());
            self.uvs.push([u, 0.0]);
            self.pos.push(v1.to_array());
            self.nrm.push(radial.to_array());
            self.uvs.push([u, 1.0]);
        }
        for i in 0..segs {
            let a = base + i * 2;
            let b = a + 1;
            let c = a + 2;
            let d = a + 3;
            self.idx.extend_from_slice(&[a, c, b, b, c, d]);
        }
    }

    pub(super) fn push_ring(
        &mut self,
        center: Vec3,
        axes: [Vec3; 2],
        ring_radius: f32,
        tube_radius: f32,
        segs: [u32; 2],
    ) {
        let [ring_segs, tube_segs] = segs;
        let [ax, ay] = axes;
        for s in 0..ring_segs {
            let a0 = (s as f32 / ring_segs as f32) * TAU;
            let a1 = ((s + 1) as f32 / ring_segs as f32) * TAU;
            let p0 = center + (ax * a0.cos() + ay * a0.sin()) * ring_radius;
            let p1 = center + (ax * a1.cos() + ay * a1.sin()) * ring_radius;
            self.push_cylinder(p0, p1, tube_radius, tube_radius, tube_segs);
        }
    }

    pub(super) fn push_xz_ring(
        &mut self,
        y: f32,
        ring_radius: f32,
        tube_radius: f32,
        segs: [u32; 2],
    ) {
        self.push_ring(
            Vec3::new(0.0, y, 0.0),
            [Vec3::X, Vec3::Z],
            ring_radius,
            tube_radius,
            segs,
        );
    }

    pub(super) fn push_sphere(&mut self, center: Vec3, radius: Vec3, rings: u32, segs: u32) {
        let base = self.pos.len() as u32;
        for r in 0..=rings {
            let vr = r as f32 / rings as f32;
            let phi = vr * PI;
            let sp = phi.sin();
            let cp = phi.cos();
            for s in 0..=segs {
                let vs = s as f32 / segs as f32;
                let th = vs * TAU;
                let dir = Vec3::new(sp * th.cos(), cp, sp * th.sin());
                let p = center + dir * radius;
                let n = (dir / radius.max(Vec3::splat(1e-4))).normalize_or(Vec3::Y);
                self.pos.push(p.to_array());
                self.nrm.push(n.to_array());
                self.uvs.push([vs, 1.0 - vr]);
            }
        }
        let stride = segs + 1;
        for r in 0..rings {
            for s in 0..segs {
                let a = base + r * stride + s;
                let b = a + 1;
                let c = a + stride;
                let d = c + 1;
                self.idx.extend_from_slice(&[a, b, c, b, d, c]);
            }
        }
    }

    pub(super) fn finish(self, name: &str) -> MeshAsset {
        let mut mesh = MeshAsset {
            name: name.into(),
            positions: self.pos,
            normals: self.nrm,
            uvs: self.uvs,
            joints: Vec::new(),
            weights: Vec::new(),
            indices: self.idx,
            bounds_center: [0.0; 3],
            bounds_radius: 1.0,
            flags: MeshFlags::DAG_ELIGIBLE,
            bake_surface: None,
        };
        mesh.compute_bounds();
        mesh.set_cpu_retention(MeshCpuRetention::ReleaseAfterGpuUpload);
        mesh
    }
}
