use super::*;
use engine_assets::{MaterialAsset, primitives};
use engine_render_core::{
    CameraSnapshot, DenoiseMode, DirectMode, GeometryTuning, GpuStreamStats, IndirectMode,
    ParticleMode, PcgMode, RenderOptions, ShadowMode,
};
use engine_runtime::EngineRuntime;
use engine_runtime::scene::CelestialFrame;
use engine_world::{ClusterGeometryComponent, EntitySpawnDesc, GeometryMode};
use glam::{DVec3, Vec3};
use std::sync::Arc;

const SIZE: [u32; 2] = [641, 359];
const CENTER: DVec3 = DVec3::new(4., 310., 4.);
const DIRECTION: DVec3 = DVec3::new(0., 0.8, 0.6);

fn fixture() -> Result<(EngineRuntime, StudioScene, CelestialFrame)> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        size: SIZE,
        render: RenderOptions {
            shadow: ShadowMode::Vsm,
            rays: engine_render_core::SecondaryRays::Screen,
            direct: DirectMode::Clustered,
            indirect: IndirectMode::Ibl,
            particles: ParticleMode::Off,
            pcg: PcgMode::Off,
            reflections: engine_render_core::SurfaceMode::Off,
            transmission: engine_render_core::SurfaceMode::Off,
            radiance_cache: engine_render_core::RadianceMode::Off,
            denoise: DenoiseMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    engine.world.update_streaming(scene.sample_camera(0.).0)?;
    engine.render_config.enable_taa = false;
    engine.render_config.capture_visibility = true;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
        false,
        FrameInput::WARMUP,
    );
    Ok((engine, scene, cel))
}

fn single_level() -> GeometryTuning {
    GeometryTuning {
        instance_hierarchy: false,
        instance_hiz: false,
        node_hiz: false,
        cluster_hiz: false,
        cluster_samples: false,
        expansion_groups: 0,
        ..Default::default()
    }
}

fn capture(
    engine: &mut EngineRuntime,
    view: &CameraSnapshot,
    phase: &str,
    setting: GeometryTuning,
    count: usize,
    input: FrameInput,
) -> Result<(Arc<[u64]>, GpuStreamStats)> {
    engine.render_config.geometry = setting;
    let mut out = engine.step_frame(view.clone(), input, true, None, phase)?;
    if count > 1 {
        // A cold high-density view can require more uploads than the fixed
        // warmup allows. Only compare cuts of the same resident geometry.
        // Preserve single-frame tests of moving and newly unoccluded views.
        let mut quiet = u32::from(settled(&out.metrics.gpu_stream));
        let mut n = 1;
        while (n < count || quiet < QUIET) && n < MAX_WARMUP as usize {
            out = engine.step_frame(view.clone(), input, true, None, phase)?;
            n += 1;
            quiet = if settled(&out.metrics.gpu_stream) {
                quiet + 1
            } else {
                0
            };
        }
        let s = &out.metrics.gpu_stream;
        println!(
            "NDAG view settled in {n} frames, {} stream pages, {} far clusters",
            s.geom_stream_pages_resident, s.shadow_far_clusters
        );
        assert!(quiet >= QUIET, "streaming did not converge");
    }
    let stats = out.metrics.gpu_stream;
    assert_eq!(
        (stats.traversal.overflow, stats.traversal.shadow_spill),
        (0, 0)
    );
    assert!(!stats.shadow_retried);
    Ok((out.metrics.visibility.unwrap(), stats))
}

// Look into an empty region. Only the test objects can write depth here.
fn synthetic_fixture() -> Result<(EngineRuntime, CameraSnapshot)> {
    let mut engine = EngineRuntime::new(
        engine_runtime::EngineConfig {
            width: SIZE[0],
            height: SIZE[1],
            render: RenderOptions {
                shadow: ShadowMode::Vsm,
                rays: engine_render_core::SecondaryRays::Screen,
                direct: DirectMode::Clustered,
                indirect: IndirectMode::Ibl,
                particles: ParticleMode::Off,
                pcg: PcgMode::Off,
                reflections: engine_render_core::SurfaceMode::Off,
                transmission: engine_render_core::SurfaceMode::Off,
                radiance_cache: engine_render_core::RadianceMode::Off,
                denoise: DenoiseMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    )?;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    engine.render_config.enable_taa = false;
    engine.render_config.capture_visibility = true;
    let mut view = standalone_camera(
        SIZE,
        CENTER - 12. * DIRECTION,
        CENTER,
        20.65,
        Vec3::new(0.3, -0.8, 0.5),
    );
    view.fov_y_rad = 60_f32.to_radians();
    view.near = 0.065;
    Ok((engine, view))
}

fn compare(a: &[u64], b: &[u64]) {
    assert_eq!(a.len(), (SIZE[0] * SIZE[1]) as usize);
    assert_eq!(a.len(), b.len());
    let mut changed = 0usize;
    let mut missing = 0usize;
    let mut worst = 0f32;
    for (index, (&x, &y)) in a.iter().zip(b).enumerate() {
        let z = |v: u64| f32::from_bits((v >> 32) as u32);
        let (before, after) = (z(x), z(y));
        if before != after && changed < 4 {
            println!(
                "Vis64 mismatch at ({},{}): {x:016x} vs {y:016x}",
                index % SIZE[0] as usize,
                index / SIZE[0] as usize
            );
        }
        changed += usize::from(before != after);
        missing += usize::from((before == 0.) != (after == 0.));
        worst = worst.max((before - after).abs());
    }
    println!(
        "NDAG raw depth differences {changed}, coverage differences {missing}, max delta {worst}"
    );
    assert_eq!(missing, 0);
    assert_eq!(changed, 0);
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn ndag_city_audit_sample_rejection_and_temporal_culling() -> Result<()> {
    let (mut engine, scene, cel) = fixture()?;
    let plain = single_level();

    // Phase 1: sample rejection preserves depth across pixel phases on the 0.57 view.
    // Run first while only 0.57 pages exist so unrelated earlier views cannot hit
    // idle-page eviction mid-comparison.
    {
        let filtered = GeometryTuning {
            cluster_samples: true,
            ..plain
        };
        let limits = engine.render_config.page_budgets;
        let mut saved = 0;
        for jitter in [[0., 0.], [0.875, -0.75], [-0.375, 0.625]] {
            let view = make_camera(
                scene.camera(),
                scene.sample_camera(0.57),
                SIZE,
                SIZE,
                &cel,
                [jitter[0] / SIZE[0] as f32, jitter[1] / SIZE[1] as f32],
            );
            let (depth, before) =
                capture(&mut engine, &view, cel.phase, plain, 8, FrameInput::WARMUP)?;
            engine.render_config.page_budgets.geometry_installs = 0;
            engine.render_config.page_budgets.texture_uploads = 0;
            let (visible, after) = capture(
                &mut engine,
                &view,
                cel.phase,
                filtered,
                8,
                FrameInput::interactive(0., 0.),
            )?;
            engine.render_config.page_budgets = limits;
            compare(&depth, &visible);
            assert_eq!(
                before.geom_stream_pages_resident,
                after.geom_stream_pages_resident
            );
            println!(
                "Sample phase {jitter:?} submitted triangles {} -> {}, bricks {} -> {}",
                before.effective_cluster_tris_main,
                after.effective_cluster_tris_main,
                before.voxel_bricks_rendered,
                after.voxel_bricks_rendered
            );
            assert!(after.effective_cluster_tris_main <= before.effective_cluster_tris_main);
            saved += before.effective_cluster_tris_main - after.effective_cluster_tris_main;
        }
        assert!(saved > 0);
    }

    // Phase 2: fused walk, temporal culling, raster audit (at 0.32), and moving recovery.
    let mut frame = |at, setting: GeometryTuning, count, input| {
        let view = make_camera(
            scene.camera(),
            scene.sample_camera(at),
            SIZE,
            SIZE,
            &cel,
            [0.; 2],
        );
        // Freeze stream installations on the reference draw. A disk read
        // completing between the two submissions must not refine its cut.
        let limits = engine.render_config.page_budgets;
        if count == 1 && !setting.instance_hierarchy {
            engine.render_config.page_budgets.geometry_installs = 0;
            engine.render_config.page_budgets.texture_uploads = 0;
        }
        let result = capture(&mut engine, &view, cel.phase, setting, count, input);
        engine.render_config.page_budgets = limits;
        result
    };
    let mut seen = [false; 4];
    for at in [0., 0.32, 0.57] {
        let (depth, base) = frame(at, plain, 28, FrameInput::WARMUP)?;
        assert_eq!(base.traversal.fused_groups, 0);
        assert_eq!(base.traversal.deferred, 0);
        seen[0] |= base.traversal.simple > 0;
        seen[1] |= base.traversal.complex > 0;
        assert!(base.traversal.ranges > 0 && base.traversal.ranges < base.traversal.range_clusters);
        if at == 0.32 {
            assert_eq!(base.raster_work, [0; 14]);
            let audit = GeometryTuning {
                raster_audit: true,
                ..plain
            };
            let (audited, stats) = frame(at, audit, 8, FrameInput::WARMUP)?;
            let [tris, boxes, covered, lost, mask, cut, hw, hw_lost, ..] = stats.raster_work;
            println!("Audited raster work {:?}", stats.raster_work);
            assert!(tris > 0 && tris <= stats.effective_cluster_tris_main);
            assert!(boxes >= covered && covered >= lost && covered > 0);
            assert!(hw > 0 && hw >= hw_lost && mask >= cut);
            compare(&depth, &audited);
        }
        let (fused, wide) = frame(
            at,
            GeometryTuning {
                expansion_groups: 32768,
                ..plain
            },
            10,
            FrameInput::WARMUP,
        )?;
        assert!(wide.traversal.fused_groups > 0 && wide.traversal.shadow_ranges > 0);
        assert!(wide.traversal.shadow_shared > 0);
        // Fusing can conservatively visit children whose parent would have
        // been rejected. The winning depth must nevertheless be bit-identical.
        assert_eq!(base.shadow_far_clusters, wide.shadow_far_clusters);
        compare(&depth, &fused);
        let (temporal, culled) = frame(at, GeometryTuning::default(), 12, FrameInput::WARMUP)?;
        seen[2] |= culled.traversal.deferred > 0;
        assert!(culled.traversal.recovered <= culled.traversal.deferred);
        seen[3] |= culled.traversal.cell_frustum > 0;
        compare(&depth, &temporal);
    }
    assert_eq!(seen, [true; 4]);
    // Alternate reference and temporal frames. A newly revealed surface must
    // recover on the first moving frame, before the history has settled.
    let mut recovered = 0;
    for step in 1..=20 {
        let at = 0.57 + step as f32 * 0.001;
        let (moving, a) = frame(at, GeometryTuning::default(), 1, FrameInput::WARMUP)?;
        // Re-render the same presentation instant. A second warmup tick would
        // advance the indexed HLOD masks independently of the NDAG traversal.
        let (reference, b) = frame(at, plain, 1, FrameInput::interactive(0., 0.))?;
        assert_eq!(
            a.static_blocks.transition_rows,
            b.static_blocks.transition_rows
        );
        assert_eq!(b.geom_pages_uploaded_this_frame, 0);
        assert_eq!(b.svt_tiles_uploaded_this_frame, 0);
        assert_eq!(a.geom_stream_pages_resident, b.geom_stream_pages_resident);
        compare(&reference, &moving);
        recovered += a.traversal.recovered + b.traversal.recovered;
    }
    assert!(
        recovered > 0,
        "moving camera did not exercise instance recovery"
    );
    Ok(())
}

#[test]
#[ignore = "requires Vulkan"]
fn ndag_synthetic_wide_meshlet_coverage_occlusion_and_skin_bounds() -> Result<()> {
    let (mut engine, view) = synthetic_fixture()?;
    let reference = single_level();
    let phase = "Night";
    let mut spawned = Vec::new();

    // Phase 1: wide meshlet rasterizes all 128 triangles on both HW and SW paths.
    {
        // Unroll the sphere's UV grid into a single, front-facing 8x8 patch.
        // Its projected diameter is about 34 pixels. Every triangle covers a
        // pixel, including the last seven-bit ID and the second vertex batch.
        let mut grid = primitives::uv_sphere(8, 8);
        grid.name = "wide-grid".into();
        let vertical = Vec3::X.cross(DIRECTION.as_vec3());
        for (pos, &[u, v]) in grid.positions.iter_mut().zip(&grid.uvs) {
            *pos = ((u - 0.5) * Vec3::X + (v - 0.5) * vertical).to_array();
        }
        grid.normals.fill((-DIRECTION.as_vec3()).to_array());
        grid.compute_bounds();
        let mesh = engine.assets.insert_named("depth/grid", grid);
        let material = engine
            .assets
            .insert_named("depth/grid-material", MaterialAsset::default());
        let width = 23.5 * 12. * 2. * (0.5 * view.fov_y_rad).tan() / SIZE[1] as f32;
        let id = engine.world.spawn(EntitySpawnDesc {
            mesh: mesh.id,
            material: material.id,
            world_position: CENTER,
            scale: Vec3::splat(width),
            bounds_radius: width,
            ..Default::default()
        })?;
        assert!(engine.world.insert_component(
            id,
            ClusterGeometryComponent {
                mode: GeometryMode::ClusterLod,
                ..Default::default()
            }
        ));
        spawned.push(id);
        let mut frame = |limit| {
            capture(
                &mut engine,
                &view,
                phase,
                GeometryTuning {
                    software_triangle_px: limit,
                    raster_audit: true,
                    ..reference
                },
                8,
                FrameInput::WARMUP,
            )
        };
        let (hw, fixed) = frame(0.)?;
        let (sw, compute) = frame(GeometryTuning::MAX_TRIANGLE_PX)?;
        assert_eq!(fixed.raster_work[0], 0);
        assert_eq!(compute.raster_work[0], 128);
        let mut seen = [false; 128];
        for (&a, &b) in hw.iter().zip(sw.iter()) {
            let depth = |v: u64| f32::from_bits((v >> 32) as u32);
            assert_eq!(depth(a) > 0., depth(b) > 0.);
            if depth(a) > 0. {
                assert!((depth(a) - depth(b)).abs() <= depth(a) * 1e-5);
                assert_eq!(a & 127, b & 127);
                seen[(b & 127) as usize] = true;
            }
        }
        assert!(seen.into_iter().all(|hit| hit));
    }
    for id in spawned.drain(..) {
        engine.world.despawn(id);
    }

    // Phase 2: coverage and opaque jobs share a list without writing depth through holes.
    {
        let assets = engine.assets.clone();
        let settings = GeometryTuning {
            software_triangle_px: 0.,
            raster_audit: true,
            ..reference
        };
        let frame =
            |e: &mut EngineRuntime| capture(e, &view, phase, settings, 8, FrameInput::WARMUP);
        let mesh = assets.insert_named("depth/mesh", primitives::uv_sphere(32, 24));
        let back = assets.insert_named("depth/opaque", MaterialAsset::default());
        let front = assets.insert_named("depth/coverage", MaterialAsset::default());
        let spawn = |e: &mut EngineRuntime, material, position| -> Result<_> {
            let id = e.world.spawn(EntitySpawnDesc {
                mesh: mesh.id,
                material,
                world_position: position,
                scale: Vec3::splat(1.6),
                bounds_radius: 2.,
                ..Default::default()
            })?;
            assert!(e.world.insert_component(
                id,
                ClusterGeometryComponent {
                    mode: GeometryMode::ClusterLod,
                    ..Default::default()
                }
            ));
            Ok(id)
        };
        spawned.push(spawn(&mut engine, back.id, CENTER)?);
        let (background, _) = frame(&mut engine)?;
        spawned.push(spawn(&mut engine, front.id, CENTER - 5. * DIRECTION)?);
        let (opaque, _) = frame(&mut engine)?;
        let center = (SIZE[0] / 2 + SIZE[0] * (SIZE[1] / 2)) as usize;
        assert!(opaque[center] >> 32 > background[center] >> 32 && background[center] >> 32 > 0);
        for alpha in [0., 1.] {
            assets.insert_with_id(
                front.id,
                MaterialAsset {
                    base_color: [1., 1., 1., alpha],
                    alpha_cutoff: 0.5,
                    ..Default::default()
                },
            );
            let (seen, s) = frame(&mut engine)?;
            let [_, _, _, _, samples, clipped, ..] = s.raster_work;
            assert!(
                samples > 0
                    && if alpha == 0. {
                        clipped == samples
                    } else {
                        clipped == 0
                    }
            );
            compare(&seen, if alpha == 0. { &background } else { &opaque });
        }
    }
    for id in spawned.drain(..) {
        engine.world.despawn(id);
    }

    // Phase 3: recovers complete Morton cells as soon as the occluder leaves.
    {
        let frame = |e: &mut EngineRuntime, setting, count| {
            capture(e, &view, phase, setting, count, FrameInput::WARMUP)
        };
        let material = engine
            .assets
            .insert_named("occlusion/material", MaterialAsset::default());
        let sphere = engine
            .assets
            .insert_named("occlusion/sphere", primitives::uv_sphere(32, 16));
        let cube = engine
            .assets
            .insert_named("occlusion/wall", primitives::unit_cube());
        let spawn = |e: &mut EngineRuntime, mesh, position, scale: Vec3, mode| -> Result<_> {
            let object = EntitySpawnDesc {
                mesh,
                material: material.id,
                world_position: position,
                scale,
                bounds_radius: scale.length(),
                ..Default::default()
            };
            let id = e.world.spawn(object)?;
            e.world.insert_component(
                id,
                ClusterGeometryComponent {
                    mode,
                    ..Default::default()
                },
            );
            Ok(id)
        };
        for i in 0..96 {
            let offset = DVec3::X * (f64::from(i % 12) - 5.5)
                + DVec3::new(0., 0.6, -0.8) * (f64::from(i / 12) - 3.5);
            spawned.push(spawn(
                &mut engine,
                sphere.id,
                CENTER + offset * 0.16,
                Vec3::splat(0.07),
                GeometryMode::ClusterLod,
            )?);
        }
        let wall = spawn(
            &mut engine,
            cube.id,
            CENTER - 6. * DIRECTION,
            Vec3::splat(4.5),
            GeometryMode::Traditional,
        )?;
        let (hidden, stats) = frame(&mut engine, GeometryTuning::default(), 11)?;
        let stats = stats.traversal;
        println!("Occluded Morton cells {stats:?}");
        assert!(stats.cell_hiz >= 32 && stats.deferred >= 96);
        assert_eq!(stats.recovered, 0);
        engine.world.despawn(wall);
        let (exposed, _) = frame(&mut engine, GeometryTuning::default(), 1)?;
        let (depth, _) = frame(&mut engine, reference, 1)?;
        assert!(
            hidden
                .iter()
                .zip(exposed.iter())
                .any(|(x, y)| x >> 32 != y >> 32)
        );
        assert!(depth.iter().filter(|x| *x >> 32 != 0).count() > 100);
        compare(&depth, &exposed);
        let (_, stats) = frame(&mut engine, reference, 1)?;
        println!("Revealed Morton cells {:?}", stats.traversal);
        assert!(stats.traversal.recovered >= 96);
    }
    for id in spawned.drain(..) {
        engine.world.despawn(id);
    }

    // Phase 4: skin bounds include unweighted vertices in a mixed mesh.
    {
        let frame = |e: &mut EngineRuntime, setting, count| {
            capture(e, &view, phase, setting, count, FrameInput::WARMUP)
        };
        let pixels = |depth: &[u64]| depth.iter().filter(|x| *x >> 32 != 0).count();
        let (empty, _) = frame(&mut engine, reference, 4)?;
        assert_eq!(pixels(&empty), 0);

        let source = probe_actor(&mut engine)?;
        engine.world.insert_component(
            source,
            engine_runtime::AgentPolicy {
                enabled: false,
                ..Default::default()
            },
        );
        let far = glam::Mat4::from_translation(Vec3::X * 64.);
        engine
            .world
            .component_mut::<engine_uaf::UafInstance>(source)
            .unwrap()
            .palette = vec![far];
        let mut model = primitives::uv_sphere(32, 16);
        model.joints = vec![[0; 4]; model.positions.len()];
        model.weights = vec![[1., 0., 0., 0.]; model.positions.len()];
        let handle = engine
            .assets
            .insert_named("occlusion/skinned", model.clone());
        let material = engine
            .assets
            .insert_named("occlusion/skin-material", MaterialAsset::default());
        let actor_mesh = engine.world.spawn(EntitySpawnDesc {
            mesh: handle.id,
            material: material.id,
            world_position: CENTER,
            ..Default::default()
        })?;
        engine.world.insert_bundle(
            actor_mesh,
            (
                engine_world::SkinComponent {
                    pose_source: source,
                },
                ClusterGeometryComponent {
                    mode: GeometryMode::ClusterLod,
                    ..Default::default()
                },
            ),
        );
        let (moved, _) = frame(&mut engine, reference, 6)?;
        assert_eq!(engine.agent(source).unwrap().uaf.palette, [far]);
        assert_eq!(
            pixels(&moved),
            0,
            "fully weighted sphere must move out of view"
        );
        for (vertex, weights) in model.positions.iter().zip(&mut model.weights) {
            if vertex[0] <= 0. {
                *weights = [0.; 4];
            }
        }
        engine.assets.insert_with_id(handle.id, model);
        let (mixed, stats) = frame(&mut engine, GeometryTuning::default(), 6)?;
        let stats = stats.traversal;
        println!(
            "Mixed-weight skin visible: {} pixels, {} complex nodes",
            pixels(&mixed),
            stats.complex
        );
        assert!(stats.complex > 0 && pixels(&mixed) > 100);
        let (unoccluded, _) = frame(&mut engine, reference, 1)?;
        compare(&unoccluded, &mixed);
    }
    Ok(())
}
