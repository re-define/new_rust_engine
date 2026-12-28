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
fn khr_blas_pool_caches_static_and_refits_dynamic_on_gpu() -> Result<()> {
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
        joints: Vec::new(),
        weights: Vec::new(),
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
    assert_eq!(pool.static_blas_map.get(&id).unwrap().address, first.address);

    // Cache hit emits zero additional builds.
    let second = pool
        .ensure_static(&device, id, &mesh, true, &mut builds)?
        .expect("cached static KHR BLAS");
    assert_eq!(first.address, second.address);
    assert_eq!(builds.len(), 1);

    // Dynamic BLAS builds once with surface_data then refits in place preserving both addresses.
    let deletions = DeferredDeletionQueue::default();
    let ent = EntityId::new(0, 1);
    let dyn0 = pool
        .ensure_or_refit_dynamic(
            &device,
            (id, ent),
            1,
            &mesh.positions,
            &mesh,
            true,
            &mut builds,
            0,
            &deletions,
        )?
        .expect("built dynamic KHR BLAS");
    assert_eq!(builds.len(), 2);
    assert_ne!(dyn0.data, 0);
    let shifted = [[0.0, 1.0, 0.0], [2.0, 1.0, 0.0], [0.0, 3.0, 0.0]];
    let dyn1 = pool
        .ensure_or_refit_dynamic(
            &device,
            (id, ent),
            2,
            &shifted,
            &mesh,
            true,
            &mut builds,
            0,
            &deletions,
        )?
        .expect("refit dynamic KHR BLAS");
    assert_eq!(dyn0.address, dyn1.address);
    assert_eq!(dyn0.data, dyn1.data);
    assert_eq!(builds.len(), 3);
    Ok(())
}
