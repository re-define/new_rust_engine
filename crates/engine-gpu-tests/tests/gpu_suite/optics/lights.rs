//! Compare direct lighting against exhaustive evaluation with identical emitters and shadows.
use super::*;
use engine_render_core::{CameraExposure, DenoiseMode, DirectMode, LightSamples, LocalShadows};
use engine_world::LightComponent;

mod dense;
mod graph;
pub(super) mod indirect;
mod visibility;

struct Samples {
    mean: [f32; 3],
    error: f32,
    delta: f32,
    last: Vec<u8>,
}

// Average RGB, per-channel absolute error and temporal difference in a
// fixed ROI. Keep at most two captures, independent of the frame count.
fn samples(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    exact: &[u8],
    radius: u32,
    warmup: usize,
) -> Result<Samples> {
    const COUNT: usize = 32;
    let mut mean = [0.; 3];
    let (mut error, mut delta) = (0_u64, 0_u64);
    let mut last = Vec::new();
    for t in 0..COUNT {
        let now = image(e, cam, phase, if t == 0 { warmup + 1 } else { 1 })?;
        for i in center_pixels(radius) {
            for c in 0..3 {
                mean[c] += f32::from(now[i + c]);
                error += u64::from(now[i + c].abs_diff(exact[i + c]));
                if t != 0 {
                    delta += u64::from(now[i + c].abs_diff(last[i + c]));
                }
            }
        }
        last = now;
    }
    let pixels = (4 * radius * radius) as f32;
    Ok(Samples {
        mean: mean.map(|sum| sum / (pixels * COUNT as f32)),
        error: error as f32 / (pixels * 3. * COUNT as f32),
        delta: delta as f32 / (pixels * 3. * (COUNT - 1) as f32),
        last,
    })
}

fn crowded_options() -> RenderOptions {
    RenderOptions {
        exposure: CameraExposure::Fixed { gain_ev: 0. },
        direct: DirectMode::Clustered,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        local_shadows: LocalShadows::Mega,
        shadow: ShadowMode::Mega,
        ..Default::default()
    }
}

#[test]
#[ignore = "requires Vulkan NV clusters"]
fn odd_viewport_covers_the_last_row_with_and_without_visibility_jobs() -> Result<()> {
    const ODD: [u32; 2] = [641, 359];
    let (mut e, cam, phase, validation) = fixture_sized(
        RenderOptions {
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            shadow: ShadowMode::Mega,
            denoise: DenoiseMode::Off,
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            ..Default::default()
        },
        20.65,
        ODD,
    )?;
    let wall = e.assets.insert_named(
        "edge/matte",
        MaterialAsset {
            roughness: 0.96,
            ..Default::default()
        },
    );
    let cube = e.assets.insert_named("edge/box", primitives::unit_cube());
    e.world.spawn(EntitySpawnDesc {
        mesh: cube.id,
        material: wall.id,
        world_position: cam.world_pos + DVec3::Z * 4.,
        scale: Vec3::new(20., 20., 0.2),
        bounds_radius: 20.,
        ..Default::default()
    })?;
    spawn_light(
        &mut e,
        cam.world_pos + DVec3::Z,
        LightComponent::point([1., 0.7, 0.2], 42., 14., 0.).with_casts_shadows(true),
    )?;
    let mut draw = |mode, shadows| -> Result<_> {
        e.render_config.options.direct = mode;
        e.render_config.options.local_shadows = shadows;
        let out = step_warmup(&mut e, &cam, phase, 11)?;
        let work = out.metrics.gpu_stream.mega_work;
        let jobs = out.metrics.gpu_stream.mega_traversal;
        assert_eq!(
            jobs.iter().sum::<u32>(),
            work[1],
            "lost or duplicated direct queries"
        );
        assert_eq!(
            jobs[0] + jobs[1],
            0,
            "automatic hardware mode pretraced a ray"
        );
        if shadows == LocalShadows::Contact {
            assert_eq!(jobs[3], work[1]);
        }
        eprintln!("odd extent {mode:?} {shadows:?} cells/queries/holes/shared={work:?}");
        Ok((out.rgba8.unwrap(), work))
    };
    let (reference, exact_work) = draw(DirectMode::Clustered, LocalShadows::Mega)?;
    assert_eq!(exact_work, [0; 4]);
    let [width, height] = ODD;
    assert_eq!(reference.len(), (width * height * 4) as usize);
    assert!(reference[reference.len() - 4] > 50);
    for (mode, shadow) in [
        (DirectMode::Mega, LocalShadows::Mega),
        (DirectMode::MegaFull, LocalShadows::Mega),
        (DirectMode::Mega, LocalShadows::Off),
        (DirectMode::MegaFull, LocalShadows::Contact),
    ] {
        let (result, [cells, queries, holes, shared]) = draw(mode, shadow)?;
        let stride = mode.sample_stride();
        assert_eq!(cells, width.div_ceil(stride) * height.div_ceil(stride));
        assert_eq!(holes + shared, width * height);
        if stride == 1 {
            assert_eq!(holes, 0);
        }
        if shadow == LocalShadows::Off {
            assert_eq!(queries, 0);
        } else {
            assert_eq!(queries, cells);
        }
        let worst = reference
            .iter()
            .zip(&result)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(worst <= 3, "{mode:?} {shadow:?} max error={worst}");
    }
    finish_fixture(e, validation)
}

#[test]
#[ignore = "requires Vulkan NV clusters"]
fn direct_lighting_estimators_and_dense_crowd() -> Result<()> {
    let (mut e, cam, phase, validation) = fixture(crowded_options())?;
    let mut ids = Vec::new();

    // Phase 1 (cold start): dense 96-lamp lighting tracks visibility, cuts, dominant switch, and removal.
    ids.extend(dense::check_dense_lighting(&mut e, &cam, phase)?);

    // Phase 2: direct estimators share shadow visibility and caster coverage.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            shadow: ShadowMode::Mega,
            ..Default::default()
        },
    )?;
    ids.extend(check_direct_estimators(&mut e, &cam, phase)?);

    despawn_all(&mut e.world, &mut ids);
    finish_fixture(e, validation)
}

#[test]
#[ignore = "requires Vulkan NV clusters"]
fn glossy_crowd_and_area_shadow_visibility() -> Result<()> {
    let (mut e, cam, phase, validation) = fixture(crowded_options())?;
    let mut ids = Vec::new();

    // Phase 1 (cold start): glossy receiver follows a small key light in a 65-light crowd.
    ids.extend(dense::check_glossy_receiver(&mut e, &cam, phase)?);

    // Phase 2: area soft shadow preserves coverage and tracks disocclusion.
    clear_phase(&mut e, &mut ids, &cam, phase, crowded_options())?;
    ids.extend(visibility::check_soft_shadow_coverage_and_disocclusion(
        &mut e, &cam, phase,
    )?);

    // Phase 3: distant offscreen occlusion updates visibility without receiver edits.
    clear_phase(&mut e, &mut ids, &cam, phase, crowded_options())?;
    ids.extend(visibility::check_distant_occlusion_updates_visibility(
        &mut e, &cam, phase,
    )?);

    // Phase 4: TubeArea per-sample BRDF integration decouples specular & diffuse occlusion.
    clear_phase(&mut e, &mut ids, &cam, phase, crowded_options())?;
    ids.extend(visibility::check_tube_per_sample_brdf_partial_occlusion(
        &mut e, &cam, phase,
    )?);

    despawn_all(&mut e.world, &mut ids);
    finish_fixture(e, validation)
}

fn check_direct_estimators(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
) -> Result<Vec<engine_core::EntityId>> {
    use engine_assets::{
        MaterialGraph,
        material_graph::{Input, Node},
    };
    let mut ids = Vec::new();
    let assets = e.assets.clone();
    let cube = assets.insert_named("visibility/cube", primitives::unit_cube());
    let matte = assets.insert_named(
        "visibility/matte",
        MaterialAsset {
            roughness: 0.95,
            ..Default::default()
        },
    );
    let cutout = MaterialAsset {
        alpha_cutoff: 0.5,
        program: Some(
            MaterialGraph {
                nodes: vec![Node::Input(Input::Parameter), Node::Channel(0, 3)],
                opacity: Some(1),
                ..Default::default()
            }
            .compile()?,
        ),
        ..Default::default()
    };
    let blocker = assets.insert_named("visibility/cutout", cutout.clone());
    for (p, scale, m) in [
        (DVec3::Z * 4., Vec3::new(12., 12., 0.25), matte.id),
        (
            DVec3::new(1.5, 0., 2.4),
            Vec3::new(1.2, 3., 0.6),
            blocker.id,
        ),
    ] {
        ids.push(spawn_traditional(
            e,
            EntitySpawnDesc {
                mesh: cube.id,
                material: m,
                world_position: cam.world_pos + p,
                scale,
                bounds_radius: scale.max_element(),
                ..Default::default()
            },
            true,
        )?);
    }
    let lamp = |e: &mut EngineRuntime, x, y, power| {
        spawn_light(
            e,
            cam.world_pos + DVec3::new(x, y, 1.),
            LightComponent::point([1., 0.75, 0.5], power, 10., 0.03).with_casts_shadows(true),
        )
    };
    ids.push(lamp(e, 3., 0., 36.)?);
    let blocked = capture(e, cam, phase, 12)?;
    e.render_config.options.direct = DirectMode::Clustered;
    let reference = capture(e, cam, phase, 8)?;
    e.render_config.options.local_shadows = LocalShadows::Off;
    let lit = capture(e, cam, phase, 8)?;
    e.render_config.options.local_shadows = LocalShadows::Mega;
    let mut hole = cutout;
    hole.parameter[3] = 0.;
    assets.insert_with_id(blocker.id, hole);
    let transparent = capture(e, cam, phase, 8)?;
    println!(
        "Shadowed mega {blocked:?}, exact {reference:?}, disabled {lit:?}, cutout {transparent:?}"
    );
    assert!(reference[0] + 50. < lit[0] && blocked[0] + 50. < lit[0]);
    assert!((0..3).all(|i|(blocked[i]-reference[i]).abs()<3. && (lit[i]-transparent[i]).abs()<4.));
    for i in 0..12 {
        ids.push(lamp(
            e,
            -2. + i as f64 * 0.35,
            ((i * 5) % 9) as f64 * 0.28 - 1.,
            2. + i as f32 * 0.35,
        )?);
    }
    let exact = capture(e, cam, phase, 15)?;
    e.render_config.options.direct = DirectMode::Mega;
    let mut mean = [0.; 3];
    for _ in 0..16 {
        let c = capture(e, cam, phase, 2)?;
        for i in 0..3 {
            mean[i] += c[i] / 16.;
        }
    }
    println!("13 lights, exact {exact:?}, sampled mean {mean:?}");
    assert!((0..3).all(|i| (exact[i] - mean[i]).abs() < 8.));
    // Keep sky and GI deterministic to isolate the sampled direct term.
    let raw = measure_direct_drift(e, cam, phase, true)?;
    let filtered = measure_direct_drift(e, cam, phase, false)?;
    println!("13 lights frame-to-frame error without TAA {raw:.4} -> {filtered:.4}");
    assert!(filtered < raw);
    Ok(ids)
}

fn measure_direct_drift(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    cold: bool,
) -> Result<f64> {
    let step = if cold {
        FrameInput::WARMUP.with_camera_cut()
    } else {
        FrameInput::WARMUP
    };
    let mut previous = Vec::<u8>::new();
    let mut sum = 0u64;
    for t in 0..32 {
        if let Some(now) = e.step_frame(cam.clone(), step, t >= 16, None, phase)?.rgba8 {
            sum += now
                .iter()
                .zip(&previous)
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum::<u64>();
            previous = now;
        }
    }
    Ok(sum as f64 / (15. * 3. * f64::from(SIZE[0] * SIZE[1])))
}
