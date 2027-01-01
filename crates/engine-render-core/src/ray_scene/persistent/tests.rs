use super::*;
use crate::ray_scene::{static_emit::StaticEmitCache, wind::WindRequests};
use anyhow::Result;
use engine_assets::{FAST_GEO_PAGE_BIT, GeometryMode, StaticFrame, StaticRow};
use engine_core::AssetId;
use std::collections::HashMap;

fn wind_page(
    id: u32,
    mesh: AssetId,
    origin: DVec3,
    mode: GeometryMode,
    xs: &[f32],
) -> Arc<StaticPage> {
    let cube = engine_assets::primitives::unit_cube();
    Arc::new(StaticPage {
        foliage: None,
        id,
        origin,
        mesh,
        material: AssetId(7),
        policy: engine_assets::ClusterGeometryComponent {
            mode,
            ..Default::default()
        },
        tint: 0,
        wind: true,
        cast_shadow: true,
        far_shadow: false,
        horizon: false,
        rows: xs
            .iter()
            .map(|&x| {
                StaticRow::from_model(Mat4::from_translation(glam::Vec3::X * x), &cube, 1., 0)
            })
            .collect(),
        sources: Box::default(),
        original_rows: xs.len() as u32,
        center: origin,
        radius: xs.iter().copied().map(f32::abs).fold(0., f32::max) + 1.,
        max_scale: 1.,
    })
}

#[test]
fn fast_geo_id_reuse_removes_stale_blas_until_replacement_is_ready() -> Result<()> {
    let page = |mesh| {
        wind_page(
            FAST_GEO_PAGE_BIT | 5,
            mesh,
            DVec3::ZERO,
            GeometryMode::Auto,
            &[0.],
        )
    };
    let mut cache = StaticEmitCache::default();
    let mut pool = PersistentRayPool::default();
    let old = AssetId(1);
    let new = AssetId(2);
    let pose = HashMap::from([(
        (old, 0),
        Blas {
            address: 0xb0,
            data: 1,
        },
    )]);
    let mut bottom = HashMap::from([(
        old,
        Blas {
            address: 0xa0,
            data: 2,
        },
    )]);
    let mut frame = StaticFrame {
        fast_geo_pages: vec![page(old)],
        wind: Some((0, 0)),
        ..Default::default()
    };
    let mut sync = |pool: &mut PersistentRayPool,
                    frame: &StaticFrame,
                    bottom: &HashMap<_, _>,
                    epoch|
     -> Result<(bool, u32)> {
        let base = pool.collect_static_wind(
            frame,
            frame.wind,
            DVec3::ZERO,
            &mut WindRequests::default(),
            |_| {},
        );
        pool.begin_frame(DVec3::ZERO);
        let changes = pool.sync_static_pages(
            StaticSyncInput {
                blocks: frame,
                bottom,
                wind_map: &pose,
                wind_base: base,
                materials: &|_| RayMaterial::default(),
                surface_edits: 0,
                surface_pool_edits: 0,
                prep_epoch: epoch,
            },
            &mut cache,
        )?;
        pool.sync_static_partition_tracking();
        Ok(changes)
    };
    assert_eq!(sync(&mut pool, &frame, &bottom, 1)?, (true, 1));
    // Active wind row emits its pose in dynamic slot 0 (`PTLAS_PARTITION_GLOBAL`) and clears
    // its static slot once so steady-state wind never dirties 128m static partitions.
    assert_eq!(pool.patches.len(), 1);
    assert_eq!(pool.patches[0].inst.id_and_mask & 0x00ff_ffff, 0);
    assert_eq!(pool.patches[0].inst.blas, 0xb0);
    assert_eq!(pool.clear_slots, [RAY_DYN_RESERVED as u32]);
    assert!(pool.wind_hidden_static.contains(RAY_DYN_RESERVED as u32));
    frame.fast_geo_pages[0] = page(new);
    assert_eq!(sync(&mut pool, &frame, &bottom, 2)?, (true, 0));
    assert!(pool.residents.is_empty() && pool.patches.is_empty());
    assert_eq!(pool.clear_slots, [RAY_DYN_RESERVED as u32]);
    assert!(!pool.wind_hidden_static.contains(RAY_DYN_RESERVED as u32));
    bottom.insert(
        new,
        Blas {
            address: 0xc0,
            data: 3,
        },
    );
    assert_eq!(sync(&mut pool, &frame, &bottom, 3)?, (true, 0));
    assert_eq!(pool.patches[0].inst.blas, 0xc0);
    assert_eq!(pool.static_high_water, RAY_DYN_RESERVED + 1);
    assert_eq!(sync(&mut pool, &frame, &bottom, 4)?, (false, 0));
    assert!(pool.patches.is_empty());
    // Replace the resident by a different page whose near-field wind immediately
    // takes the recycled slot back out of the static partition.
    frame.fast_geo_pages[0] = wind_page(
        FAST_GEO_PAGE_BIT | 6,
        old,
        DVec3::ZERO,
        GeometryMode::Auto,
        &[0.],
    );
    bottom.get_mut(&old).unwrap().address = 0xd0;
    assert_eq!(sync(&mut pool, &frame, &bottom, 5)?, (true, 1));
    assert_eq!(pool.clear_slots, [RAY_DYN_RESERVED as u32]);
    assert_eq!(pool.patches.len(), 1);
    assert_eq!(pool.patches[0].inst.blas, 0xb0);
    // A recycled slot restores the current binding once, never the retired 0xa0.
    frame.wind = None;
    assert_eq!(sync(&mut pool, &frame, &bottom, 6)?, (false, 0));
    assert_eq!(pool.patches.len(), 1);
    assert_eq!(pool.patches[0].inst.blas, 0xd0);
    assert_eq!(sync(&mut pool, &frame, &bottom, 7)?, (false, 0));
    assert!(pool.patches.is_empty());
    frame.wind = Some((0, 0));
    assert_eq!(sync(&mut pool, &frame, &bottom, 8)?, (false, 1));
    pool.invalidate_all();
    bottom.clear();
    assert_eq!(sync(&mut pool, &frame, &bottom, 9)?, (true, 0));
    assert_eq!(pool.clear_slots, [RAY_DYN_RESERVED as u32]);
    Ok(())
}

#[test]
fn dag_retirement_rebinds_an_unchanged_page_even_when_the_mesh_remains_active() -> Result<()> {
    use crate::ray_scene::{RayScene, dag_blas::DagBlasPool};
    use engine_rhi_vulkan::DeferredDeletionQueue;

    let id = AssetId(11);
    let frame = StaticFrame {
        pages: vec![wind_page(
            0,
            id,
            DVec3::ZERO,
            GeometryMode::Traditional,
            &[0.],
        )],
        ..Default::default()
    };
    let mut scene = RayScene::default();
    let sync = |scene: &mut RayScene, epoch| -> Result<bool> {
        scene.persistent.begin_frame(DVec3::ZERO);
        let empty_wind = HashMap::new();
        let (changed, _) = scene.persistent.sync_static_pages(
            StaticSyncInput {
                blocks: &frame,
                bottom: &scene.bottom,
                wind_map: &empty_wind,
                wind_base: None,
                materials: &|_| RayMaterial::default(),
                surface_edits: 0,
                surface_pool_edits: 0,
                prep_epoch: epoch,
            },
            &mut scene.static_emit_cache,
        )?;
        scene.persistent.sync_static_partition_tracking();
        Ok(changed)
    };
    let old = Blas {
        address: DagBlasPool::encode_indirect_blas(3),
        data: 0,
    };
    scene.bottom.insert(id, old);
    scene.touched.insert(id, scene.epoch);
    assert!(sync(&mut scene, 1)?);
    assert!(!sync(&mut scene, 2)?);

    // The raster DAG expires before the traditional page referencing the same asset.
    let deferred = DeferredDeletionQueue::default();
    scene.last_tlas_slot = Some(0);
    scene.invalidate_mesh_binding(id);
    scene.unregister_dag_asset(3, 7, &deferred);
    scene.retire_meshes(false, &Default::default(), 5, 7, &deferred);
    assert!(scene.touched.contains_key(&id));
    assert!(!scene.has_static_blas(id));
    assert!(scene.last_tlas_slot.is_none());
    scene.bottom.insert(AssetId(12), old);
    scene.bottom.insert(
        id,
        Blas {
            address: 0xc0,
            data: 1,
        },
    );
    assert!(sync(&mut scene, 3)?);
    assert_eq!(scene.persistent.patches[0].inst.blas, 0xc0);
    assert!(!sync(&mut scene, 4)?);
    Ok(())
}

#[test]
fn recycled_material_rebinds_only_the_affected_static_ray_page() -> Result<()> {
    let mut pool = PersistentRayPool::default();
    let mut cache = StaticEmitCache::default();
    let mesh = AssetId(11);
    let bottom = HashMap::from([(
        mesh,
        Blas {
            address: 10,
            data: 20,
        },
    )]);
    let page = |id| wind_page(id, mesh, DVec3::ZERO, GeometryMode::Auto, &[0.]);
    let mut other = page(0);
    Arc::get_mut(&mut other).unwrap().material = AssetId(8);
    let frame = StaticFrame {
        pages: vec![other],
        fast_geo_pages: vec![page(FAST_GEO_PAGE_BIT)],
        ..Default::default()
    };
    // Same pages and asset versions throughout. An unrelated eviction changes
    // the pool first, then material 7 is reallocated while its page is resident.
    for (epoch, slot, expected_writes) in [(1, 5, 2), (2, 5, 0), (3, 9, 1), (4, 9, 0)] {
        pool.begin_frame(DVec3::ZERO);
        let (changed, _) = pool.sync_static_pages(
            StaticSyncInput {
                blocks: &frame,
                bottom: &bottom,
                wind_map: &HashMap::new(),
                wind_base: None,
                materials: &|key| RayMaterial {
                    slot: if key.base == AssetId(7) { slot } else { 3 },
                    ..Default::default()
                },
                surface_edits: 0,
                surface_pool_edits: epoch.min(3) as u32,
                prep_epoch: epoch,
            },
            &mut cache,
        )?;
        assert_eq!(pool.patches.len(), expected_writes);
        assert_eq!(changed, expected_writes != 0);
        assert!(pool.clear_slots.is_empty());
        if epoch == 3 {
            assert_eq!(pool.patches[0].bind.material, slot);
            assert_eq!(pool.patches[0].inst.blas, 10);
        }
        if epoch == 1 {
            pool.ptlas_initialized = true;
        }
        assert!(pool.ptlas_initialized);
    }
    Ok(())
}

#[test]
fn wind_updates_tree_parts_at_all_heights_and_restores_ground_cover_on_exit() -> Result<()> {
    let origin = DVec3::new(1_000_000_000.125, 42., -2_000_000_000.);
    let [grass, wood, crown] = [AssetId(11), AssetId(12), AssetId(13)];
    // All rows share a phase. Slot 2 is at the cutoff and slot 5 uses indexed geometry.
    let mut frame = StaticFrame {
        pages: vec![
            wind_page(
                0,
                grass,
                origin,
                GeometryMode::Auto,
                &[30., 2., 22., 4., -36.],
            ),
            wind_page(1, grass, origin, GeometryMode::Traditional, &[0.]),
        ],
        fast_geo_pages: vec![wind_page(
            FAST_GEO_PAGE_BIT,
            grass,
            origin,
            GeometryMode::ClusterLod,
            &[0., 32.],
        )],
        ..Default::default()
    };
    // Slots 8..11 and 11..14 are paired stems and crowns at the same roots.
    for (id, mesh, y, radius) in [(1, wood, 12., 12.), (2, crown, 19., 6.)] {
        let mut page = wind_page(
            FAST_GEO_PAGE_BIT | id,
            mesh,
            origin,
            GeometryMode::ClusterLod,
            &[3., 22., 120.],
        );
        let p = Arc::get_mut(&mut page).unwrap();
        if mesh == crown {
            // The primary crown never appears in the BLAS or wind-pose tables.
            p.mesh = AssetId(14);
            p.foliage = Some(engine_assets::FoliageGeometry {
                ray_mesh: crown,
                ray_material: p.material,
                canopy_height_m: 25,
            });
        }
        p.center.y += f64::from(y);
        p.radius += radius;
        for row in &mut p.rows {
            row.bounds[1] = y;
            row.bounds[3] = radius;
        }
        frame.fast_geo_pages.push(page);
    }
    let mut pool = PersistentRayPool::default();
    let mut cache = StaticEmitCache::default();
    let blas = |address| Blas {
        address,
        data: address + 10,
    };
    let bottom = HashMap::from([(grass, blas(10)), (wood, blas(12)), (crown, blas(14))]);
    let poses = HashMap::from([
        ((grass, 3), blas(11)),
        ((wood, 3), blas(13)),
        ((crown, 3), blas(15)),
    ]);
    let mut sync = |epoch, x, height, enabled: bool, expected: &[u64]| -> Result<_> {
        let base = pool.collect_static_wind(
            &frame,
            enabled.then_some((3, 5)),
            origin + DVec3::new(x, height, 0.),
            &mut WindRequests::default(),
            |_| {},
        );
        pool.begin_frame(origin);
        let changes = pool.sync_static_pages(
            StaticSyncInput {
                blocks: &frame,
                bottom: &bottom,
                wind_map: &poses,
                wind_base: base,
                materials: &|_| RayMaterial::default(),
                surface_edits: 0,
                surface_pool_edits: 0,
                prep_epoch: epoch,
            },
            &mut cache,
        )?;
        pool.sync_static_partition_tracking();
        assert_eq!(changes, (epoch == 1, expected.len() as u32));
        assert_eq!(pool.static_high_water, RAY_DYN_RESERVED + 14);
        let mut static_patches = Vec::new();
        let mut dyn_poses = Vec::new();
        for p in &pool.patches {
            let raw = (p.inst.id_and_mask & 0x00ff_ffff) as usize;
            assert_eq!(p.bind.batch, p.inst.blas + 10);
            if raw >= RAY_DYN_RESERVED {
                static_patches.push((raw - RAY_DYN_RESERVED, p.inst.blas));
            } else {
                dyn_poses.push(p.inst.blas);
            }
        }
        dyn_poses.sort_unstable();
        assert_eq!(dyn_poses, expected);
        static_patches.sort_unstable();
        let mut clears = pool
            .clear_slots
            .iter()
            .map(|&s| s as usize - RAY_DYN_RESERVED)
            .collect::<Vec<_>>();
        clears.sort_unstable();
        Ok((static_patches, clears))
    };
    let all = &[11, 11, 11, 13, 13, 13, 15, 15, 15];
    let trees = &all[3..];
    assert_eq!(
        sync(1, 0., 0., true, all)?,
        (
            vec![(0, 10), (2, 10), (4, 10), (5, 10), (7, 10)],
            vec![1, 3, 6, 8, 9, 10, 11, 12, 13],
        )
    );
    let leaving = vec![(1, 10), (3, 10), (6, 10)];
    let entering = vec![0, 2, 7];
    assert_eq!(sync(2, 32., 0., true, all)?, (leaving, entering.clone()));
    assert_eq!(sync(3, 32., 0., true, all)?, (vec![], vec![]));
    // Flying up releases only the grass slots. Paired tree parts keep swaying.
    assert_eq!(
        sync(4, 32., 24., true, trees)?,
        (vec![(0, 10), (2, 10), (7, 10)], vec![])
    );
    assert_eq!(sync(5, 32., 48., true, trees)?, (vec![], vec![]));
    assert_eq!(sync(6, 32., 175., true, trees)?, (vec![], vec![]));
    assert_eq!(sync(7, 32., 0., true, all)?, (vec![], entering));
    // Disabling wind restores every original binding exactly once.
    let restored = vec![
        (0, 10),
        (2, 10),
        (7, 10),
        (8, 12),
        (9, 12),
        (10, 12),
        (11, 14),
        (12, 14),
        (13, 14),
    ];
    assert_eq!(sync(8, 32., 0., false, &[])?, (restored, vec![]));
    assert_eq!(sync(9, 32., 0., false, &[])?, (vec![], vec![]));
    Ok(())
}

fn patch(slot: u32, blas: u64) -> RayPatch {
    RayPatch {
        inst: RayInstance {
            transform: [0.0; 12],
            id_and_mask: slot | (3u32 << 24),
            flags: 0,
            blas,
        },
        bind: Binding {
            batch: blas,
            material: 1,
            tint: 0,
        },
    }
}

#[test]
fn ray_slot_ops_deduplicate_patches_and_prevent_clear_from_wiping_reused_slots() {
    let mut pool = PersistentRayPool::default();
    pool.begin_frame(DVec3::ZERO);

    let base = RAY_DYN_RESERVED as u32;
    // Move live entries in both lists and then edit those moved entries again.
    pool.push_static_patch(patch(base, 0x1000));
    pool.push_static_patch(patch(base + 1, 0x1100));
    pool.push_static_clear(base);
    pool.push_static_patch(patch(base + 1, 0x2100));
    pool.push_static_clear(base + 2);
    pool.push_static_patch(patch(base, 0x2000));
    pool.push_static_patch(patch(base + 2, 0x2200));
    pool.push_static_clear(base + 2);
    pool.push_static_clear(base + 2);
    pool.update_ptlas_config();
    pool.sync_static_partition_tracking();

    assert_eq!(pool.clear_slots, [base + 2]);
    assert_eq!(pool.ptlas_dirty_static_scratch, [base + 1, base]);
    assert_eq!(pool.patches.len(), 2);
    assert_eq!(pool.patches[0].inst.blas, 0x2100);
    assert_eq!(pool.patches[1].inst.blas, 0x2000);
}

#[test]
fn dense_static_cut_reuses_fragmented_slots_and_rejects_overflow_before_mutation() -> Result<()> {
    let mesh = AssetId(3);
    let dense = |id, rows| {
        let mut page = wind_page(id, mesh, DVec3::ZERO, GeometryMode::Auto, &[0.]);
        let p = Arc::get_mut(&mut page).unwrap();
        p.rows = vec![p.rows[0]; rows].into_boxed_slice();
        p.original_rows = rows as u32;
        page
    };
    let mut frame = StaticFrame {
        pages: vec![dense(0, 4), dense(1, RAY_STATIC_CAPACITY - 5)],
        ..Default::default()
    };
    let mut pool = PersistentRayPool::default();
    let mut cache = StaticEmitCache::default();
    let blas = Blas {
        address: 10,
        data: 20,
    };
    let bottom = HashMap::from([(mesh, blas)]);
    let mut sync = |pool: &mut PersistentRayPool, frame: &StaticFrame, epoch| -> Result<bool> {
        pool.begin_frame(DVec3::ZERO);
        pool.emit_dynamic(
            Mat4::IDENTITY,
            blas,
            Surface {
                material: RayMaterial::default(),
                tint: 0,
                casts: true,
            },
        );
        let empty_wind = HashMap::new();
        let (changed, _) = pool.sync_static_pages(
            StaticSyncInput {
                blocks: frame,
                bottom: &bottom,
                wind_map: &empty_wind,
                wind_base: None,
                materials: &|_| RayMaterial::default(),
                surface_edits: 0,
                surface_pool_edits: 0,
                prep_epoch: epoch,
            },
            &mut cache,
        )?;
        pool.sync_static_partition_tracking();
        Ok(changed)
    };

    // All static rows occupy the same spatial partition. Its bound must fit the full cut.
    assert!(sync(&mut pool, &frame, 1)?);
    assert_eq!(pool.patches.len(), RAY_STATIC_CAPACITY);
    let cfg = pool.update_ptlas_config();
    assert!(cfg.max_instance_per_partition as usize >= RAY_STATIC_CAPACITY - 1);
    assert!(
        cfg.instance_count >= cfg.max_instance_in_global_partition + cfg.max_instance_per_partition
    );
    pool.ptlas_initialized = true;

    frame.pages.remove(0);
    assert!(sync(&mut pool, &frame, 2)?);
    let hole = RAY_DYN_RESERVED..RAY_DYN_RESERVED + 4;
    assert_eq!(pool.clear_slots.len(), hole.len());
    frame.fast_geo_pages.push(dense(FAST_GEO_PAGE_BIT, 6));
    let err = sync(&mut pool, &frame, 3).unwrap_err();
    assert!(
        err.to_string()
            .contains(&(RAY_STATIC_CAPACITY + 1).to_string())
    );
    assert_eq!(pool.residents.len(), 1);
    assert_eq!(pool.free_ranges.as_slice(), std::slice::from_ref(&hole));
    assert_eq!(pool.static_high_water, MAX_RAY_INSTANCES - 1);
    assert_eq!(pool.patches.len(), 1);

    frame.fast_geo_pages[0] = dense(FAST_GEO_PAGE_BIT, 5);
    assert!(sync(&mut pool, &frame, 4)?);
    assert_eq!(pool.patches.len(), 6);
    assert_eq!(
        pool.residents[1].ranges,
        [hole, MAX_RAY_INSTANCES - 1..MAX_RAY_INSTANCES]
    );
    assert_eq!(
        pool.patches.last().unwrap().inst.id_and_mask & 0x00ff_ffff,
        MAX_RAY_INSTANCES as u32 - 1
    );
    assert!(pool.clear_slots.is_empty() && pool.free_ranges.is_empty());
    assert_eq!(pool.ptlas_dirty_static_scratch.len(), 5);
    assert!(!sync(&mut pool, &frame, 5)?);
    assert_eq!(pool.patches.len(), 1);
    assert!(pool.ptlas_dirty_static_scratch.is_empty());
    assert_eq!(pool.update_ptlas_config(), cfg);
    assert!(pool.ptlas_initialized);
    Ok(())
}

#[test]
fn dynamic_overflow_is_counted_and_the_global_partition_fits_all_emitted_rows() {
    let mut pool = PersistentRayPool::default();
    pool.begin_frame(DVec3::ZERO);
    let blas = Blas {
        address: 0x1000,
        data: 0x2000,
    };
    let surf = Surface {
        material: RayMaterial::default(),
        tint: 0,
        casts: true,
    };
    for _ in 0..(RAY_DYN_RESERVED + 5) {
        pool.emit_dynamic(Mat4::IDENTITY, blas, surf);
    }
    assert_eq!(
        pool.dyn_stats(),
        [RAY_DYN_RESERVED as u32, RAY_DYN_RESERVED as u32, 5]
    );
    assert_eq!(
        pool.update_ptlas_config().max_instance_in_global_partition,
        pool.dyn_stats()[0]
    );
}
