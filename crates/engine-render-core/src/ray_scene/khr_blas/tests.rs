use super::*;
use engine_rhi::RayTracingBackend;

#[test]
fn cpu_skin_mesh_positions_matches_blended_palette() {
    let mesh = MeshAsset {
        bake_surface: None,
        name: "skinned_tri".into(),
        positions: vec![[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        uvs: vec![[0.0, 0.0]; 3],
        joints: vec![[0, 1, 0, 0], [1, 0, 0, 0], [0, 0, 0, 0]],
        weights: vec![[0.5, 0.5, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0; 4]],
        indices: vec![0, 1, 2],
        bounds_center: [0.0; 3],
        bounds_radius: 2.0,
        flags: engine_assets::MeshFlags::NONE,
    };
    let palette = [
        Mat4::from_translation(Vec3::new(0.0, 4.0, 0.0)),
        Mat4::from_translation(Vec3::new(0.0, 10.0, 0.0)),
    ];
    let mut out = Vec::new();
    skin_mesh_positions(&mesh, &palette, &mut out);
    assert_eq!(out.len(), 3);
    assert!((Vec3::from_array(out[0]) - Vec3::new(1.0, 7.0, 0.0)).length() < 1e-5);
    assert!((Vec3::from_array(out[1]) - Vec3::new(0.0, 12.0, 0.0)).length() < 1e-5);
    assert_eq!(out[2], [0.0, 0.0, 0.0]);
}

#[test]
fn khr_pool_reserves_exact_hits_and_only_recycles_retired_pose_buffers() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    if !device.ray_tracing_capabilities().supports_standard_khr() {
        return Ok(());
    }
    let mesh = MeshAsset {
        bake_surface: None,
        name: "test_tri".into(),
        positions: vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 3],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        joints: vec![[0; 4]; 3],
        weights: vec![[1.0, 0.0, 0.0, 0.0]; 3],
        indices: vec![0, 1, 2],
        bounds_center: [0.5, 0.5, 0.0],
        bounds_radius: 1.5,
        flags: engine_assets::MeshFlags::NONE,
    };
    let id = AssetId::from_path("test_khr_tri");
    let mut pool = KhrBlasPool::default();
    let mut builds = Vec::new();
    let first = pool
        .ensure_static(&device, id, &mesh, true, &mut builds)?
        .expect("built static KHR BLAS");
    assert_eq!(builds.len(), 1);
    assert_eq!(pool.static_count(), 1);
    assert_eq!(
        pool.static_blas_map.get(&id).unwrap().address,
        first.address
    );

    // Cache hit emits zero additional builds.
    let second = pool
        .ensure_static(&device, id, &mesh, true, &mut builds)?
        .expect("cached static KHR BLAS");
    assert_eq!(first.address, second.address);
    assert_eq!(builds.len(), 1);

    let pose = |x| [Mat4::from_translation(Vec3::X * x)];
    let binding = |b: Blas| (b.address, b.data);
    let resolve = |pool: &mut KhrBlasPool, opaque, x, builds: &mut Vec<_>| {
        pool.poses
            .resolve(&device, id, &mesh, opaque, &pose(x), builds)
    };
    pool.poses.begin(0);
    pool.poses.recycle();
    let a = resolve(&mut pool, true, 0., &mut builds)?;
    let alias = resolve(&mut pool, true, 0., &mut builds)?;
    assert_eq!(binding(a), binding(alias));
    let cutout = resolve(&mut pool, false, 0., &mut builds)?;
    assert_ne!(a.address, cutout.address);
    assert_eq!(builds.len(), 3);
    pool.poses.finish();

    // Slot 0 is still in flight. A different pose must get independent vertex and header storage.
    pool.poses.begin(1);
    pool.poses.recycle();
    let b = resolve(&mut pool, true, 1., &mut builds)?;
    assert_ne!(a.address, b.address);
    assert_ne!(a.data, b.data);
    pool.poses.finish();

    // A late draw still needs A. Reserving all hits first protects it from the first cache miss.
    pool.poses.begin(0);
    let hit = pool.poses.mark(id, true, &pose(0.)).unwrap();
    assert_eq!(binding(hit), binding(a));
    pool.poses.recycle();
    let c = resolve(&mut pool, true, 2., &mut builds)?;
    assert_ne!(c.address, a.address);
    assert_ne!(c.address, b.address);
    assert_ne!(c.address, cutout.address);
    assert_eq!(builds.len(), 5);
    pool.poses.finish();

    // Only B's submission has now retired. UPDATE keeps its BLAS and the 32-byte header.
    pool.poses.begin(1);
    pool.poses.recycle();
    let d = resolve(&mut pool, true, 3., &mut builds)?;
    assert_eq!(binding(b), binding(d));
    assert!(pool.poses.mark(id, true, &pose(1.)).is_none());
    assert_eq!(builds.len(), 6);
    let other_id = AssetId::from_path("other_khr_tri");
    let mut reversed = mesh.clone();
    reversed.indices.reverse();
    let other = pool
        .poses
        .resolve(&device, other_id, &reversed, true, &pose(3.), &mut builds)?;
    assert_ne!(other.address, d.address);
    assert_ne!(other.data, d.data);
    pool.poses.finish();

    // A hot edit of the same mesh ID retires its static and shared dynamic resources together.
    let deletions = DeferredDeletionQueue::default();
    pool.retire(|asset| asset == id, 9, &deletions);
    assert!(!pool.has_static(id));
    pool.poses.begin(1);
    let retained = pool.poses.mark(other_id, true, &pose(3.)).unwrap();
    assert_eq!(binding(retained), binding(other));
    assert!(pool.poses.mark(id, true, &pose(3.)).is_none());
    pool.poses.recycle();
    let reloaded = pool
        .poses
        .resolve(&device, id, &reversed, true, &pose(3.), &mut builds)?;
    assert_ne!(reloaded.address, d.address);
    assert_ne!(reloaded.data, d.data);
    pool.poses.finish();
    assert_eq!(deletions.collect(8), 0);
    assert_eq!(deletions.collect(9), 2);
    Ok(())
}
