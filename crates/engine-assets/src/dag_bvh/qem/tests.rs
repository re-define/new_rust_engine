use super::*;

#[test]
fn a_short_bevel_does_not_bend_the_shading_of_a_flat_panel() {
    let mut mesh = crate::primitives::unit_cube();
    mesh.positions.clear();
    mesh.normals.clear();
    mesh.uvs.clear();
    let mut triangles = vec![];
    for (row, (y, z, tilt)) in [
        (0., 0., 0.),
        (1., 0., 0.),
        (1.012, -0.003, 0.5),
        (1.024, -0.012, 1.),
    ]
    .into_iter()
    .enumerate()
    {
        for column in 0..3 {
            mesh.positions.push([column as f32 - 1., y, z]);
            mesh.normals
                .push(Vec3::new(0., tilt, 1.).normalize().to_array());
            if row < 3 && column < 2 {
                let a = 3 * row as u32 + column;
                triangles.extend([[a, a + 1, a + 3], [a + 1, a + 4, a + 3]]);
            }
        }
    }
    let reduce = |mesh: &MeshAsset, target, limit| {
        let metric = Metric {
            mesh,
            surface: None,
            world_uv: false,
        };
        simplify(metric, &triangles, &HashSet::new(), target, limit).0
    };
    for limit in [None, Some(0.02)] {
        let cut = reduce(&mesh, 10, limit);
        assert_eq!(cut.len(), 10, "still simplify the bevel");
        assert!(
            cut.iter().flatten().any(|&i| i == 4),
            "lost the planar endpoint"
        );
        assert!(!cut.iter().flatten().any(|&i| i == 7));
    }
    mesh.normals.fill(Vec3::Z.to_array());
    for p in &mut mesh.positions {
        p[2] = 0.;
    }
    assert_eq!(reduce(&mesh, 8, None).len(), 8);
}

#[test]
fn repeated_collapses_reprice_edges_and_keep_orientation() {
    let n = 24u32;
    let mut positions = Vec::new();
    let mut triangles = Vec::new();
    for z in 0..=n {
        for x in 0..=n {
            let u = (x as f32 / n as f32).powi(2);
            let v = z as f32 / n as f32;
            positions.push([u, 0.05 * (6. * u).sin() * (5. * v).cos(), v]);
            if x < n && z < n {
                let a = z * (n + 1) + x;
                triangles.extend([[a, a + n + 1, a + 1], [a + 1, a + n + 1, a + n + 2]]);
            }
        }
    }
    let simplify =
        || simplify_group_qem(&positions, &triangles, &HashSet::new(), triangles.len() / 2);
    let (cut, error) = simplify();
    assert_eq!(cut, simplify().0);
    assert!(cut.len() <= triangles.len() / 2);
    assert!(error < 0.021, "smooth patch error {error}");
    for tri in cut {
        let [a, b, c] = tri.map(|i| Vec3::from_array(positions[i as usize]));
        assert!((b - a).cross(c - a).y > 0.);
    }
}

#[test]
fn a_free_plane_reconstructs_uv_and_preserves_all_edges_and_skin() {
    let mut m = crate::primitives::unit_cube();
    m.positions.clear();
    m.uvs.clear();
    m.normals.clear();
    let mut tris = Vec::new();
    for y in 0..=10 {
        for x in 0..=10 {
            let u = x as f32 * 0.1;
            let v = y as f32 * 0.1;
            m.positions.push([u, v, 0.]);
            m.normals.push([0., 0., 1.]);
            m.uvs.push([u, v]);
            if x < 10 && y < 10 {
                let a = y * 11 + x;
                tris.extend([[a, a + 1, a + 11], [a + 1, a + 12, a + 11]]);
            }
        }
    }
    let count = m.positions.len();
    m.weights = vec![[1., 0., 0., 0.]; count];
    m.joints = vec![[3, 0, 0, 0]; count];
    let original = m.positions.clone();
    let locked = HashSet::from([60u32]);
    let cut = reduce_patch(&m, &tris, &locked, 104);
    assert!(!cut.generated.is_empty());
    assert!(cut.error < 1e-5);
    let result = cut.commit(&mut m);
    assert!(result.len() <= 104);
    assert_eq!(m.positions[..count], original);
    let used: HashSet<_> = result.iter().flatten().copied().collect();
    for i in 0..count {
        if i % 11 == 0 || i % 11 == 10 || i / 11 == 0 || i / 11 == 10 || i == 60 {
            assert!(used.contains(&(i as u32)));
        }
    }
    for i in count..m.positions.len() {
        let [x, y, z] = m.positions[i];
        assert!(x.is_finite() && y.is_finite() && z.abs() < 1e-5);
        assert!(Vec2::from(m.uvs[i]).abs_diff_eq(Vec2::new(x, y), 1e-5));
        assert_eq!(m.normals[i], [0., 0., 1.]);
        assert_eq!(m.joints[i], [3, 0, 0, 0]);
        assert_eq!(m.weights[i], [1., 0., 0., 0.]);
    }
    assert!(result.into_iter().all(|t| {
        let [a, b, c] = t.map(|i| Vec3::from(m.positions[i as usize]));
        (b - a).cross(c - a).z > 0.
    }));
}

#[test]
fn volume_constrained_sphere_keeps_area_and_has_finite_new_vertices() {
    let mut mesh = crate::primitives::uv_sphere(24, 18);
    let tris: Vec<_> = mesh
        .indices
        .chunks_exact(3)
        .map(|t| [t[0], t[1], t[2]])
        .collect();
    let measure = |vertices: &[[f32; 3]], faces: &[[u32; 3]]| {
        let mut area = 0.;
        let mut volume = 0.;
        for &face in faces {
            let [a, b, c] = face.map(|i| Vec3::from(vertices[i as usize]).as_dvec3());
            area += (b - a).cross(c - a).length();
            volume += a.dot(b.cross(c));
        }
        (area, volume)
    };
    let (a, v) = measure(&mesh.positions, &tris);
    let reduced = reduce_patch(&mesh, &tris, &HashSet::new(), tris.len() / 2);
    assert!(reduced.error.is_finite() && reduced.error > 0.);
    assert!(!reduced.generated.is_empty());
    let faces = reduced.commit(&mut mesh);
    let (area, volume) = measure(&mesh.positions, &faces);
    assert!(faces.len() * 10 <= tris.len() * 6);
    assert!(
        (volume / v - 1.).abs() < 0.01,
        "volume ratio {}",
        volume / v
    );
    assert!((area / a - 1.).abs() < 0.02, "area ratio {}", area / a);
}
