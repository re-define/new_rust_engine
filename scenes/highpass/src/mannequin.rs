//! Original segmented training mannequin. Each rigid shell follows one joint
//! of the 21-channel locomotion rig. No mesh files or character textures.
use anyhow::{Result, ensure};
use engine_assets::{MeshAsset, MeshFlags, SkeletonAsset, primitives};
use engine_uaf::MotionBank;
use glam::{Mat4, Vec3};

pub fn mannequin(bank: &MotionBank) -> Result<(SkeletonAsset, Vec<MeshAsset>)> {
    let bones = &bank.bone_names;
    ensure!(
        bones.len() == 21 && bones[0].starts_with("Hips") && bones[13].starts_with("Right leg"),
        "expected the 21-channel training rig"
    );
    let idle = &bank.poses[bank.sample_range_by_prefix("idle").map_or(0, |r| r.start)];
    let chain = [
        -1, 0, 1, 2, 3, 2, 5, 6, 7, 2, 9, 10, 11, 0, 13, 14, 15, 0, 17, 18, 19,
    ];
    let parents: Vec<Option<u16>> = chain.into_iter().map(|p| u16::try_from(p).ok()).collect();
    let mount = [
        [0., -0.02, 0.963],
        [0., 0.065, 0.],
        [0., 0.17, 0.],
        [0., 0.18, 0.],
        [0., 0.075, 0.],
        [-0.045, 0.15, 0.],
        [0., 0.13, 0.],
        [0., 0.28, 0.],
        [0., 0.24, 0.],
        [0.045, 0.15, 0.],
        [0., 0.13, 0.],
        [0., 0.28, 0.],
        [0., 0.24, 0.],
        [-0.093, -0.032, 0.],
        [0., 0.391, 0.],
        [0., 0.409, 0.],
        [0., 0.115, 0.],
        [0.093, -0.032, 0.],
        [0., 0.391, 0.],
        [0., 0.409, 0.],
        [0., 0.115, 0.],
    ];
    let mut bind = Vec::new();
    let mut global = vec![Mat4::IDENTITY; 21];
    for j in 0..21 {
        let m = Mat4::from_rotation_translation(idle.rotations[j], Vec3::from_array(mount[j]));
        global[j] = parents[j].map_or(m, |p| global[p as usize] * m);
        bind.push(m);
    }
    let skeleton = SkeletonAsset {
        name: "Courier 21".into(),
        joint_names: bones.clone(),
        parents,
        bind_local_transforms: bind,
        inverse_bind_matrices: global.iter().map(|m| m.inverse()).collect(),
    };
    let mut shells: Vec<_> = ["porcelain", "graphite", "orange", "visor"]
        .into_iter()
        .map(|n| MeshAsset {
            name: format!("Courier {n}"),
            positions: vec![],
            normals: vec![],
            uvs: vec![],
            joints: vec![],
            weights: vec![],
            indices: vec![],
            bounds_center: [0.; 3],
            bounds_radius: 0.,
            flags: MeshFlags::NONE,
            plant: None,
        })
        .collect();
    let sphere = primitives::uv_sphere(14, 10);
    let mut part = |layer: usize, j: usize, center: [f32; 3], size: [f32; 3]| {
        let mesh = &mut shells[layer];
        let offset = mesh.positions.len() as u32;
        let scale = Vec3::from_array(size);
        for (&p, &n) in sphere.positions.iter().zip(&sphere.normals) {
            mesh.positions.push(
                global[j]
                    .transform_point3(Vec3::from_array(center) + Vec3::from_array(p) * scale)
                    .to_array(),
            );
            mesh.normals.push(
                global[j]
                    .transform_vector3(Vec3::from_array(n) / scale)
                    .normalize()
                    .to_array(),
            );
            mesh.uvs.push([0., 0.]);
            mesh.joints.push([j as u16, 0, 0, 0]);
            mesh.weights.push([1., 0., 0., 0.]);
        }
        mesh.indices
            .extend(sphere.indices.iter().map(|i| i + offset));
    };
    part(1, 0, [0., -0.02, 0.], [0.32, 0.23, 0.23]);
    part(1, 1, [0., 0.035, 0.], [0.25, 0.32, 0.20]);
    part(0, 2, [0., 0.04, 0.], [0.40, 0.37, 0.26]);
    part(2, 2, [0., 0.075, 0.102], [0.19, 0.135, 0.08]);
    part(1, 3, [0., 0.036, 0.], [0.118, 0.18, 0.118]);
    part(0, 4, [0., 0.116, 0.02], [0.272, 0.30, 0.272]);
    part(1, 4, [0., 0.123, 0.081], [0.281, 0.165, 0.21]);
    part(3, 4, [0., 0.13, 0.166], [0.193, 0.04, 0.054]);
    for upper in [6, 10] {
        part(2, upper, [0., 0.025, 0.], [0.175, 0.19, 0.175]);
        part(1, upper, [0., 0.17, 0.], [0.11, 0.29, 0.11]);
        part(1, upper + 1, [0., 0., 0.], [0.13; 3]);
        part(0, upper + 1, [0., 0.123, 0.], [0.13, 0.25, 0.13]);
        part(1, upper + 2, [0., 0.056, 0.], [0.105, 0.17, 0.124]);
    }
    for thigh in [13, 17] {
        part(0, thigh, [0., 0.175, 0.], [0.17, 0.415, 0.184]);
        part(1, thigh + 1, [0., 0., 0.], [0.153; 3]);
        part(2, thigh + 1, [0., 0.07, -0.012], [0.16, 0.115, 0.156]);
        part(0, thigh + 1, [0., 0.217, 0.], [0.139, 0.376, 0.132]);
        part(1, thigh + 2, [0., 0.052, 0.02], [0.148, 0.27, 0.14]);
        part(2, thigh + 3, [0., 0.022, 0.], [0.148, 0.16, 0.104]);
    }
    for mesh in &mut shells {
        mesh.compute_bounds();
    }
    Ok((skeleton, shells))
}
