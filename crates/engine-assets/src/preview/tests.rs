use super::*;

#[test]
fn oversized_texture_preview_keeps_background_and_recovers_after_reload() {
    let registry = AssetRegistry::new();
    for (w, h, bytes) in [
        (65_536, 65_536, 0),
        (u32::MAX, u32::MAX, 4),
        (2, 1, 7),
        (0, 1, 4),
    ] {
        let texture = registry.insert_named(
            "preview",
            TextureAsset::new("large", w, h, true, vec![180; bytes]),
        );
        let output =
            render_texture_preview(&registry, texture.id, 64, 64, TextureChannelMode::Rgb).unwrap();
        assert_eq!(output.bgra8.len(), 64 * 64 * 4);
        assert!(
            output
                .bgra8
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [24, 19, 15, 255])
        );
        assert!(
            output
                .stats_lines
                .iter()
                .any(|s| s.contains("Invalid RGBA8"))
        );
    }

    // Preview accepts a complete first pixel even if a source has trailing bytes.
    let texture = registry.insert_named(
        "preview",
        TextureAsset::new("reloaded", 1, 1, true, vec![20, 40, 80, 255, 1]),
    );
    let output =
        render_texture_preview(&registry, texture.id, 64, 64, TextureChannelMode::Rgb).unwrap();
    assert_eq!(
        output.bgra8.as_chunks::<4>().0[32 * 64 + 32],
        [80, 40, 20, 255]
    );
    assert!(
        !output
            .stats_lines
            .iter()
            .any(|s| s.contains("Invalid RGBA8"))
    );
}

#[test]
fn renders_mesh_material_texture_and_skeleton_previews_with_non_uniform_pixels() {
    let reg = AssetRegistry::new();
    let tex = reg.insert_named_from_path(
        "test/checker",
        "assets/checker.png",
        TextureAsset::new(
            "checker",
            4,
            4,
            true,
            (0..16)
                .flat_map(|i| {
                    let v = if ((i % 4) + (i / 4)) % 2 == 0 {
                        240
                    } else {
                        40
                    };
                    [v, 180, 60, 255]
                })
                .collect(),
        ),
    );
    let mat = reg.insert_named(
        "test/mat",
        MaterialAsset {
            name: "CheckerPbr".into(),
            albedo_tex: Some(tex),
            roughness: 0.35,
            metallic: 0.2,
            ..Default::default()
        },
    );
    let mesh = reg.insert_named("test/cube", primitives::unit_cube());
    let skel = reg.insert_named(
        "test/skel",
        SkeletonAsset {
            name: "MiniRig".into(),
            joint_names: vec!["Root".into(), "Spine".into(), "Head".into()],
            parents: vec![None, Some(0), Some(1)],
            inverse_bind_matrices: vec![
                Mat4::IDENTITY,
                Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0)),
                Mat4::from_translation(Vec3::new(0.0, -1.8, 0.0)),
            ],
            bind_local_transforms: vec![
                Mat4::IDENTITY,
                Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
                Mat4::from_translation(Vec3::new(0.0, 0.8, 0.0)),
            ],
        },
    );

    let mp = render_mesh_preview(
        &reg,
        mesh.id,
        Some(mat.id),
        None,
        PreviewViewport {
            width: 160,
            height: 120,
            camera: PreviewCamera::default(),
            mode: AssetPreviewMode::Shaded,
            light: PreviewLightPreset::Studio,
            show_grid: true,
        },
    )
    .unwrap();
    assert_eq!(mp.bgra8.len(), 160 * 120 * 4);
    let (pixels, _) = mp.bgra8.as_chunks::<4>();
    assert!(pixels.iter().any(|p| *p != pixels[0]));
    assert_ne!(
        pixels[60 * 160 + 80],
        pixels[0],
        "front-facing cube center pixel was unexpectedly culled"
    );

    let matp = render_material_preview(
        &reg,
        mat.id,
        MaterialShapeMode::Sphere,
        PreviewViewport {
            width: 160,
            height: 120,
            camera: PreviewCamera::default(),
            mode: AssetPreviewMode::Wireframe,
            light: PreviewLightPreset::Outdoor,
            show_grid: true,
        },
    )
    .unwrap();
    assert_eq!(matp.bgra8.len(), 160 * 120 * 4);

    let tp = render_texture_preview(&reg, tex.id, 128, 128, TextureChannelMode::Rgba).unwrap();
    assert_eq!(tp.bgra8.len(), 128 * 128 * 4);

    let sp = render_skeleton_preview(
        &reg,
        skel.id,
        160,
        120,
        PreviewCamera::default(),
        PreviewLightPreset::Studio,
        true,
    )
    .unwrap();
    assert_eq!(sp.bgra8.len(), 160 * 120 * 4);
    assert_eq!(
        reg.record::<TextureAsset>(tex.id)
            .unwrap()
            .source_path
            .as_deref(),
        Some(Path::new("assets/checker.png"))
    );
}
