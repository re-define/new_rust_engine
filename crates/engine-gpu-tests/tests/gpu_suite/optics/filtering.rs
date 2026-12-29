//! Screen-space checks for material dispatch and coverage on real geometry.
use super::*;
use engine_assets::TextureAsset;

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn unresolved_cutout_retains_area_for_direct_and_paged_images() -> Result<()> {
    let (mut e, cam, phase) = fixture(RenderOptions {
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        shadow: ShadowMode::Vsm,
        ..Default::default()
    })?;
    e.render_config.capture_visibility = true;
    let assets = e.assets.clone();
    let mut plane = primitives::unit_cube();
    // A single face. Two independent surfaces would count the union of their masks.
    plane.indices = plane.indices[6..12].to_vec();
    for t in &mut plane.uvs {
        t[0] *= 19.;
        t[1] *= 19.;
    }
    let mesh = assets.insert_named("filter/plane", plane);
    let mat = assets.insert_named("filter/cutout", MaterialAsset::default());
    let id = e.world.spawn(EntitySpawnDesc {
        mesh: mesh.id,
        material: mat.id,
        world_position: cam.world_pos + 3. * DVec3::Z,
        scale: Vec3::new(7., 7., 0.2),
        bounds_radius: 6.,
        ..Default::default()
    })?;
    assert!(e.world.insert_bundle(
        id,
        (
            ShadowComponent { cast: false },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    ));
    for size in [64u32, 512] {
        let mut rgba8 = vec![255; (size * size * 4) as usize];
        for (i, p) in rgba8.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p[3] = if i.is_multiple_of(2) && (i / size as usize).is_multiple_of(2) {
                255
            } else {
                0
            };
        }
        let tex = assets.insert_named(
            &format!("filter/mask{size}"),
            TextureAsset::new("mask", size, size, true, rgba8),
        );
        assets.insert_with_id(
            mat.id,
            MaterialAsset {
                albedo_tex: Some(tex),
                alpha_cutoff: 0.5,
                ..Default::default()
            },
        );
        for _ in 0..14 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
        }
        let mut capture = || -> Result<Vec<bool>> {
            let out = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
            let vis = out.metrics.visibility.unwrap();
            Ok(center_pixels(78)
                .map(|pixel| f32::from_bits((vis[pixel / 4] >> 32) as u32) > cam.near / 4.)
                .collect())
        };
        let pixels = capture()?;
        let area = pixels.iter().filter(|v| **v).count() as f32 / pixels.len() as f32;
        println!("Filtered {size}², visible area {area}");
        assert!((area - 0.25).abs() < 0.03, "{size}² area {area}");
        let changed = pixels
            .iter()
            .zip(capture()?)
            .filter(|(a, b)| **a != *b)
            .count();
        assert_eq!(changed, 0, "static visibility changed");
    }
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn hot_material_edits_match_interpreted_pixels_and_release_the_program() -> Result<()> {
    use engine_assets::{
        MaterialGraph,
        material_graph::{Input, Node},
    };
    use engine_render_core::layout::MATERIAL_PBR_EXTENDED;
    let (mut e, cam, phase) = fixture(RenderOptions {
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        shadow: ShadowMode::Vsm,
        ..Default::default()
    })?;
    let assets = e.assets.clone();
    e.render_config.geometry.raster_audit = true;
    let cube = assets.insert_named("filter/swatch", primitives::unit_cube());
    let mat = assets.insert_named("filter/material", MaterialAsset::default());
    let id = e.world.spawn(EntitySpawnDesc {
        mesh: cube.id,
        material: mat.id,
        world_position: cam.world_pos + 3. * DVec3::Z,
        scale: Vec3::new(10., 10., 0.2),
        bounds_radius: 10.,
        ..Default::default()
    })?;
    assert!(e.world.insert_bundle(
        id,
        (
            ShadowComponent { cast: false },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        )
    ));
    let graph = MaterialGraph {
        nodes: vec![
            Node::Input(Input::Parameter),
            Node::Constant([0.5; 4]),
            Node::Mul(0, 1),
            Node::Input(Input::Base),
            Node::Mul(3, 2),
            Node::Constant([1.; 4]),
        ],
        color: Some(4),
        ..Default::default()
    };
    let mut sample = |parameter, extended: bool| -> Result<_> {
        // An additional opaque output forces the general interpreter without
        // changing the surface the camera sees.
        let program = MaterialGraph {
            opacity: extended.then_some(5),
            ..graph.clone()
        }
        .compile()?;
        assets.insert_with_id(
            mat.id,
            MaterialAsset {
                base_color: [0.8, 0.7, 0.6, 1.],
                parameter,
                program: Some(program),
                ..Default::default()
            },
        );
        for _ in 0..10 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, phase)?;
        }
        let frame = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        let gs = frame.metrics.gpu_stream;
        let [
            _,
            _,
            _,
            _,
            _,
            _,
            _,
            _,
            scaled,
            interpreted,
            ops,
            _,
            waves,
            programs,
        ] = gs.raster_work;
        if extended {
            assert!(
                interpreted >= SIZE[0] * SIZE[1] / 2
                    && ops >= interpreted
                    && programs >= waves
                    && waves > 0
            );
        } else {
            assert!(scaled >= SIZE[0] * SIZE[1] / 2);
        }
        let bin = if extended { MATERIAL_PBR_EXTENDED } else { 0 };
        assert!(
            gs.material_bin_pixels[bin] > SIZE[0] * SIZE[1] / 2,
            "{:?}",
            gs.material_bin_pixels
        );
        Ok((center_mean(&frame.rgba8.unwrap(), 32), gs.pooled_programs))
    };
    let red = [2., 0.2, 0.3, 1.];
    let green = [0.2, 2., 0.3, 1.];
    let (r, n) = sample(red, false)?;
    let (reference, m) = sample(red, true)?;
    let (g, k) = sample(green, false)?;
    let (again, j) = sample(red, false)?;
    println!("specialized {r:?}, interpreted {reference:?}, edited {g:?}, rebound {again:?}");
    assert_eq!((m, k, j), (n + 1, n, n));
    assert!((0..3).all(|c| (reference[c] - r[c]).abs() < 3. && (again[c] - r[c]).abs() < 3.));
    assert!(r[0] > g[0] + 8. && g[1] > r[1] + 8.);
    Ok(())
}

#[test]
#[ignore = "requires Vulkan hardware ray tracing"]
fn offscreen_non_casters_select_the_required_probe_material_path() -> Result<()> {
    use engine_render_core::RayAccelBackend;
    for backend in [RayAccelBackend::Auto, RayAccelBackend::StandardKhr] {
        check_probe_material(backend)?;
    }
    Ok(())
}

fn check_probe_material(backend: engine_render_core::RayAccelBackend) -> Result<()> {
    use engine_assets::{
        MaterialGraph,
        material_graph::{Input, Node},
    };
    use engine_render_core::{RadianceMode, SecondaryRays};
    let (mut e, cam, validation) = ray_fixture::isolated(RenderOptions {
        ray_backend: backend,
        rays: SecondaryRays::Hardware,
        indirect: IndirectMode::Gi12,
        radiance_cache: RadianceMode::Off,
        reflections: SurfaceMode::Off,
        ..Default::default()
    })?;
    let assets = e.assets.clone();
    let matte = assets.insert_named(
        "filter/receiver",
        MaterialAsset {
            base_color: [0.6, 0.6, 0.6, 1.],
            roughness: 0.95,
            metallic: 0.,
            ..Default::default()
        },
    );
    let emitter = assets.insert_named("filter/emitter", MaterialAsset::default());
    panel(&mut e, &cam, matte.id, 3., 10.)?;
    panel(&mut e, &cam, emitter.id, -2., 45.)?;

    let sample = |e: &mut EngineRuntime, m, fixed| -> Result<[f32; 3]> {
        assets.insert_with_id(emitter.id, m);
        for _ in 0..32 {
            e.step_frame(cam.clone(), FrameInput::WARMUP, false, None, "Night")?;
        }
        let frame = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, "Night")?;
        assert_eq!(frame.metrics.gpu_stream.ray_dyn_instances[0], 2);
        assert_eq!(frame.metrics.gpu_stream.fixed_opaque_surfaces, fixed);
        Ok(center_mean(&frame.rgba8.unwrap(), 20))
    };
    let red = MaterialAsset {
        base_color: [0.01, 0.01, 0.01, 1.],
        emissive: [6., 0., 0.],
        ..Default::default()
    };
    let fixed = sample(&mut e, red.clone(), true)?;
    let program = MaterialGraph {
        nodes: vec![Node::Input(Input::Parameter)],
        emission: Some(0),
        ..Default::default()
    }
    .compile()?;
    let interpreted = sample(
        &mut e,
        MaterialAsset {
            emissive: [0.; 3],
            parameter: [6., 0., 0., 1.],
            program: Some(program),
            ..red.clone()
        },
        false,
    )?;
    let cutout = sample(
        &mut e,
        MaterialAsset {
            base_color: [0.01, 0.01, 0.01, 0.],
            alpha_cutoff: 0.5,
            ..red.clone()
        },
        false,
    )?;
    let rebound = sample(&mut e, red, true)?;
    println!(
        "Hidden panel fixed {fixed:?}, interpreted {interpreted:?}, cutout {cutout:?}, rebound {rebound:?}"
    );
    assert!((fixed[0] - interpreted[0]).abs() < 8. && (fixed[0] - rebound[0]).abs() < 8.);
    assert!(fixed[0] > cutout[0] + 15.);
    e.flush_gpu()?;
    drop(e);
    validation.finish()
}
