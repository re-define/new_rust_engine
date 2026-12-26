use super::qem::simplify_group_qem;
use super::*;
use crate::foliage::FOLIAGE_BONE_COUNT;
use crate::primitives;

#[test]
fn rounding_a_center_does_not_cut_off_a_child_at_large_coordinates() {
    let x = 1_048_576.0f32;
    let y = x.next_up();
    let a = [x, 0., 0., 1.];
    let b = [y, 0., 0., 1.];
    let merged = merge_spheres(a, b);
    for child in [a, b] {
        assert!((merged[0] - child[0]).abs() + child[3] <= merged[3]);
    }

    let points = [Vec3::X * x, Vec3::X * y];
    let (_, center, extent) = cluster_bounds(points.into_iter().map(|p| (p, p)));
    let parent = merge_aabb(([x, 0., 0.], [0.; 3]), ([y, 0., 0.], [0.; 3]));
    for (c, e) in [(center, extent), parent] {
        for p in points {
            assert!((p.x - c[0]).abs() <= e[0]);
        }
    }
}

#[test]
fn tied_influences_have_a_stable_cut_and_page_order() {
    let mut mesh = primitives::unit_cube();
    mesh.joints = vec![[0; 4]; mesh.positions.len()];
    mesh.weights = vec![[0.; 4]; mesh.positions.len()];
    // All 18 joints contribute equally. Encounter the highest IDs first.
    for vertex in 0..6 {
        let top = 17 - vertex as u16 * 3;
        mesh.joints[vertex] = [top, top - 1, top - 2, 0];
        mesh.weights[vertex] = [1. / 3., 1. / 3., 1. / 3., 0.];
    }
    for triangles in [[[0, 1, 2], [3, 4, 5]], [[5, 4, 3], [2, 1, 0]]] {
        let (packed, mask) = compute_tri_cluster_bone_influences(&mesh, &triangles);
        assert_eq!(mask, 0xfff);
        assert_eq!(
            packed,
            (0..12u32).map(|bone| (bone << 8) | 21).collect::<Vec<_>>()
        );
    }
}

#[test]
fn qem_reconnects_static_export_noise_without_welding_discontinuities() {
    let mut mesh = primitives::unit_cube();
    mesh.positions[..5].fill([1., 0., 0.]);
    mesh.normals[..5].fill([0., 0., 1.]);
    mesh.uvs[..5].fill([0., 0.]);
    mesh.normals[1] = [0.0001, 0., 1.];
    mesh.uvs[2] = [1., 0.];
    mesh.normals[3] = [1., 0., 0.];
    mesh.positions[4][1] = 1e-6;
    assert_eq!(
        &simplification_vertices(&mesh, false)[..5],
        &[0, 0, 2, 3, 4]
    );
    assert_eq!(&simplification_vertices(&mesh, true)[..5], &[0, 0, 0, 3, 4]);
    mesh.flags |= crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS;
    assert_eq!(&simplification_vertices(&mesh, true)[..5], &[0, 0, 2, 3, 4]);
    mesh.joints = vec![[0; 4]; mesh.positions.len()];
    mesh.weights = vec![[1., 0., 0., 0.]; mesh.positions.len()];
    assert!(simplification_vertices(&mesh, false).is_empty());
    assert!(simplification_vertices(&mesh, true).is_empty());
}

#[test]
fn voxel_bounds_include_mixed_corners_across_offset_bricks() {
    // Neither min nor max corner of either brick gives the farthest
    // point. The diagonal (-4, 4, 1) was outside the two-point sphere.
    let boxes = [
        (Vec3::new(-4., 1., -1.), Vec3::new(-1., 4., 1.)),
        (Vec3::new(1., -4., -1.), Vec3::new(4., -1., 1.)),
    ];
    let (sphere, center, _) = cluster_bounds(boxes.into_iter());
    assert_eq!(center, [0.; 3]);
    for (lo, hi) in boxes {
        for x in [lo.x, hi.x] {
            for y in [lo.y, hi.y] {
                for z in [lo.z, hi.z] {
                    assert!(Vec3::new(x, y, z).distance(center.into()) <= sphere[3]);
                }
            }
        }
    }
    assert_eq!(sphere[3], 33.0f32.sqrt());
}

#[test]
fn qem_keeps_split_panel_coverage_and_still_reduces_interior() {
    // Every adjoining strip duplicates the seam for UVs or normals. QEM
    // point-to-plane error is zero even if an entire strip disappears.
    let mut positions = vec![];
    let mut faces = vec![];
    for i in 0..24 {
        let a = i as f32 * 0.125;
        let b = a + 0.125;
        let v = positions.len() as u32;
        positions.extend([[a, 0., 0.], [b, 0., 0.], [b, 1., 0.], [a, 1., 0.]]);
        faces.extend([[v, v + 1, v + 2], [v, v + 2, v + 3]]);
    }
    let (result, _) = simplify_group_qem(&positions, &faces, &HashSet::new(), 24);
    assert_eq!(result.len(), faces.len(), "open panels lost triangles");
    assert_eq!(result, faces);
    // A connected planar grid has reducible vertices away from its perimeter.
    positions.clear();
    faces.clear();
    for y in 0..=6 {
        for x in 0..=6 {
            let v = positions.len() as u32;
            positions.push([x as f32, y as f32, 0.]);
            if x < 6 && y < 6 {
                faces.extend([[v, v + 1, v + 8], [v, v + 8, v + 7]]);
            }
        }
    }
    let (result, _) = simplify_group_qem(&positions, &faces, &HashSet::new(), 48);
    assert!(result.len() < faces.len());
    let boundary = |tris: &[[u32; 3]]| {
        let mut edges = HashSet::new();
        for &[a, b, c] in tris {
            for (v, w) in [(a, b), (b, c), (c, a)] {
                if !edges.remove(&(w, v)) {
                    edges.insert((v, w));
                }
            }
        }
        edges
    };
    assert_eq!(boundary(&result), boundary(&faces));
}

#[test]
fn disconnected_leaf_cards_need_multiple_brick_clusters() {
    let mut cards = primitives::unit_cube();
    cards.positions.clear();
    cards.indices.clear();
    for z in 0..8 {
        for y in 0..8 {
            for x in 0..10 {
                let start = cards.positions.len() as u32;
                let p = Vec3::new(x as f32, y as f32, z as f32);
                for v in [Vec3::ZERO, Vec3::X, Vec3::X + Vec3::Y, Vec3::Y] {
                    cards.positions.push((p + v * 0.73).to_array());
                }
                cards.indices.extend([0, 1, 2, 0, 2, 3].map(|i| start + i));
            }
        }
    }
    cards.normals = vec![Vec3::Z.to_array(); cards.positions.len()];
    cards.uvs = vec![[0., 0.]; cards.positions.len()];
    cards.compute_bounds();
    crate::foliage::skin_foliage_mesh(&mut cards);
    let dag = bake_mesh_dag_bvh(&cards, true).unwrap();
    assert!(dag.voxel_cluster_count >= 2 && dag.lod_level_count >= 3);
    assert!(
        dag.meshlets
            .iter()
            .any(|m| m.flags & MESHLET_FLAG_VOXEL_BRICKS != 0 && m.parent_error.is_infinite())
    );
    assert!(
        dag.voxel_bricks
            .iter()
            .all(|b| (b.joint_idx() as usize) < FOLIAGE_BONE_COUNT)
    );
}

#[test]
fn material_response_cannot_bias_cluster_selection() {
    use crate::{AssetRegistry, MaterialAsset};
    fn bytes<T: bytemuck::Pod>(values: &[T]) -> &[u8] {
        bytemuck::cast_slice(values)
    }

    let mut mesh = primitives::uv_sphere(32, 24);
    let mut bake = |color, roughness, emissive, voxels| {
        let mat = MaterialAsset {
            base_color: color,
            roughness,
            emissive,
            ..Default::default()
        };
        mesh.bind_bake_surface(&mat, &AssetRegistry::new());
        bake_mesh_dag_bvh(&mesh, voxels).unwrap()
    };
    for voxels in [false, true] {
        let dull = bake([0.08, 0.2, 0.04, 1.], 0.9, [0.; 3], voxels);
        let bright = bake([0.95, 0.3, 0.5, 1.], 0.05, [60., 20., 4.], voxels);
        assert_eq!(dull.meshlet_vertices, bright.meshlet_vertices);
        assert_eq!(dull.meshlet_triangles, bright.meshlet_triangles);
        assert_eq!(
            bytes(&dull.generated_vertices),
            bytes(&bright.generated_vertices)
        );
        assert_eq!(bytes(&dull.meshlets), bytes(&bright.meshlets));
        assert_eq!(bytes(&dull.groups), bytes(&bright.groups));
        assert_eq!(bytes(&dull.bvh_nodes), bytes(&bright.bvh_nodes));
        assert_eq!(
            bytemuck::bytes_of(&dull.cuts),
            bytemuck::bytes_of(&bright.cuts)
        );
        if voxels {
            assert!(!dull.voxel_cells.is_empty());
            assert_ne!(
                dull.voxel_cells[0].color_rough,
                bright.voxel_cells[0].color_rough
            );
            assert_ne!(dull.voxel_cells[0].emission, bright.voxel_cells[0].emission);
        }
    }
}

#[test]
fn unified_mixed_tri_voxel_dag_sggx_and_nanite_skinning_are_strictly_monotonic() {
    let mut sphere = primitives::uv_sphere(32, 24);
    sphere.flags |= crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK;
    crate::foliage::skin_foliage_mesh(&mut sphere);
    let dag = bake_mesh_dag_bvh(&sphere, true).expect("bake unified DAG+BVH");
    assert!(
        dag.lod_level_count >= 3,
        "expected multi-level unified DAG, got {}",
        dag.lod_level_count
    );
    assert!(dag.bvh_depth >= 2 && dag.bvh_depth <= 6);
    assert!(dag.has_voxel_bricks && dag.voxel_cluster_count > 0);
    assert!(dag.cuts.triangles > 0 && dag.cuts.voxels > 0);
    assert!(!dag.voxel_bricks.is_empty() && !dag.voxel_cells.is_empty());
    assert!(
        !dag.cluster_bone_influences.is_empty(),
        "expected NaniteEncodeSkinning bone influences"
    );
    assert!(dag.root_group_count >= 1);
    assert_eq!(
        (dag.root_group_start + dag.root_group_count) as usize,
        dag.groups.len(),
        "root groups must be partitioned contiguously at tail"
    );
    for g in &dag.groups[..dag.root_group_start as usize] {
        assert!(g.parent_error.is_finite());
    }
    for g in &dag.groups[dag.root_group_start as usize..] {
        assert!(g.parent_error.is_infinite());
    }

    let mut root_voxel_clusters = 0usize;
    for m in &dag.meshlets {
        assert!(
            m.cluster_error < m.parent_error,
            "strict DAG monotonicity violated: {} >= {}",
            m.cluster_error,
            m.parent_error
        );
        assert!(
            m.bone_influence_count > 0,
            "skinned meshlet must carry bone influences"
        );
        if (m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0 {
            assert!(m.vertex_count <= MAX_MESHLET_VERTS as u32);
            assert!(m.triangle_count <= MAX_MESHLET_TRIS as u32);
        } else {
            assert!(m.vertex_count >= 1 && m.vertex_count <= MAX_BRICKS_PER_VOXEL_CLUSTER as u32);
            if m.parent_error.is_infinite() {
                root_voxel_clusters += 1;
            }
        }
    }
    assert!(
        root_voxel_clusters >= 1,
        "voxel-fallback DAG root must reduce cleanly into Voxel Cluster(s)"
    );

    for c in &dag.voxel_cells {
        assert!(
            c.properties & 255 == 255,
            "ordinary UVs must preserve neutral AO at every voxel level"
        );
        let cov_u8 = (c.exposed_mask >> 6) & 0xFF;
        let ndf_alpha_u8 = (c.packed_normal >> 24) & 0xFF;
        assert!(cov_u8 > 0, "expected ray-traced coverage in GpuVoxelCell");
        assert!(
            (2..=253).contains(&ndf_alpha_u8),
            "expected valid SGGX ndf_alpha_u8, got {ndf_alpha_u8}"
        );
    }
    for b in &dag.voxel_bricks {
        let rev64 = (b.rev_occ_lo as u64) | ((b.rev_occ_hi as u64) << 32);
        let occ64 = rev64.reverse_bits();
        assert_eq!(occ64.count_ones(), b.cell_count());
        assert!((b.joint_idx() as usize) < FOLIAGE_BONE_COUNT);
    }
    // Verify exact DAG parent-cluster <-> child-group dependency links!
    let mut covered_non_root = vec![false; dag.root_group_start as usize];
    for (cid, &cg) in dag.cluster_child_group.iter().enumerate() {
        if cg != u32::MAX {
            let pg = dag.meshlets[cid].group_idx as usize;
            assert!(
                dag.group_lod_levels[pg] > dag.group_lod_levels[cg as usize],
                "parent group LOD must strictly exceed child group LOD"
            );
            if (cg as usize) < covered_non_root.len() {
                covered_non_root[cg as usize] = true;
            }
        }
    }
    assert!(
        covered_non_root.iter().all(|&c| c),
        "every non-root DAG group must have at least one parent cluster"
    );
}

#[test]
fn voxel_skinning_preserves_bone_indices_at_or_above_cluster_influence_limit() {
    let mut sphere = primitives::uv_sphere(32, 24);
    sphere.flags |= crate::types::MeshFlags::ALLOW_VOXEL_FALLBACK;
    let n = sphere.positions.len();
    sphere.joints = vec![[15, 23, 0, 0]; n];
    sphere.weights = vec![[0.7, 0.3, 0.0, 0.0]; n];
    let dag = bake_mesh_dag_bvh(&sphere, true).expect("bake skinned high-bone voxel DAG");
    assert!(!dag.voxel_bricks.is_empty());
    assert!(
        dag.voxel_bricks.iter().all(|b| b.joint_idx() == 15),
        "dominant voxel brick bone must remain 15 instead of folding onto 11"
    );
    let voxel_cluster_bones: Vec<u32> = dag
        .meshlets
        .iter()
        .filter(|m| (m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0)
        .flat_map(|m| {
            let s = m.bone_influence_offset as usize;
            let e = s + m.bone_influence_count as usize;
            dag.cluster_bone_influences[s..e]
                .iter()
                .map(|&packed| packed >> 8)
        })
        .collect();
    assert!(!voxel_cluster_bones.is_empty());
    assert!(voxel_cluster_bones.contains(&15));
    assert!(voxel_cluster_bones.contains(&23));
    assert!(!voxel_cluster_bones.contains(&11));
}

#[test]
fn tiny_quad_and_proxy_hlod_meshes_bake_into_cluster_dag() {
    use crate::types::MeshFlags;
    let mut quad = MeshAsset {
        name: "tiny_sign_quad".into(),
        positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
        normals: vec![[0., 0., 1.]; 4],
        uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
        joints: Vec::new(),
        weights: Vec::new(),
        indices: vec![0, 1, 2, 0, 2, 3],
        bounds_center: [0.5, 0.5, 0.],
        bounds_radius: 0.71,
        bake_surface: None,
        flags: MeshFlags::DAG_ELIGIBLE,
    };
    assert!(is_dag_eligible_mesh(&quad));
    let dag = bake_mesh_dag_bvh(&quad, false).expect("2-tri quad must bake into 1-cluster DAG");
    assert_eq!(dag.meshlets.len(), 1);
    assert_eq!(dag.meshlets[0].triangle_count, 2);
    assert_eq!(dag.root_group_count, 1);

    // HLOD proxy meshes with DAG_ELIGIBLE also enter unified Cluster-LOD / MegaGeometry.
    quad.flags = MeshFlags::PROXY_HLOD | MeshFlags::DAG_ELIGIBLE;
    assert!(is_dag_eligible_mesh(&quad));
    assert!(bake_mesh_dag_bvh(&quad, false).is_some());

    // Water and traditional terrain remain excluded.
    quad.flags = MeshFlags::DAG_ELIGIBLE | MeshFlags::WATER;
    assert!(!is_dag_eligible_mesh(&quad));
    quad.flags = MeshFlags::DAG_ELIGIBLE | MeshFlags::TERRAIN_TRADITIONAL;
    assert!(!is_dag_eligible_mesh(&quad));
}
