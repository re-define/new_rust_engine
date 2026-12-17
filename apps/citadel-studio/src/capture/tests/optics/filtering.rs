//! Count committed depth samples, independent of lighting, exposure and TAA.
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
        for (i, p) in rgba8.chunks_exact_mut(4).enumerate() {
            p[3] = if i.is_multiple_of(2) && (i / size as usize).is_multiple_of(2) {
                255
            } else {
                0
            };
        }
        let tex = assets.insert_named(
            &format!("filter/mask{size}"),
            TextureAsset {
                name: "mask".into(),
                width: size,
                height: size,
                srgb: true,
                rgba8,
            },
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
