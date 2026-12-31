use super::*;
use gltf::image::{Data, Format};

#[test]
fn gltf_png_channels_alpha_policy_and_high_depth_fallback_survive_import() -> Result<()> {
    use image::ColorType;
    let dir = tempfile::tempdir()?;
    let samples: [(ColorType, &[u8], [u8; 4]); 5] = [
        (ColorType::L8, &[42], [42, 42, 42, 255]),
        (ColorType::La8, &[13, 89], [13, 89, 0, 255]),
        (ColorType::Rgb8, &[21, 32, 43], [21, 32, 43, 255]),
        (ColorType::Rgba8, &[15, 25, 35, 45], [15, 25, 35, 45]),
        (ColorType::L16, &[0, 0], [255; 4]),
    ];
    let mut images = Vec::new();
    for (i, (color, bytes, _)) in samples.iter().enumerate() {
        let name = format!("{i}.png");
        image::save_buffer(dir.path().join(&name), bytes, 1, 1, *color)?;
        images.push(serde_json::json!({ "uri": name }));
    }
    let path = dir.path().join("channels.gltf");
    let document = serde_json::json!({
        "asset": { "version": "2.0" },
        "images": images,
        "textures": [{ "source": 3 }, { "source": 1 }],
        "materials": [{
            "alphaMode": "MASK", "alphaCutoff": 0.3,
            "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } },
            "normalTexture": { "index": 1 }
        }]
    });
    std::fs::write(&path, serde_json::to_vec(&document)?)?;
    let registry = AssetRegistry::new();
    load_gltf_scene(&registry, "sample", &path, ShadingModel::PBR)?;
    let textures = registry.iter::<TextureAsset>();
    assert_eq!(textures.len(), samples.len());
    for (i, (_, _, expected)) in samples.iter().enumerate() {
        let (handle, tex) = textures
            .iter()
            .find(|(_, tex)| tex.name == format!("sample_tex_{i}"))
            .context("missing imported texture")?;
        assert_eq!(tex.rgba8, *expected);
        assert_eq!(tex.srgb, i != 1);
        let record = registry.record::<TextureAsset>(handle.id).unwrap();
        assert_eq!(
            record.source_path,
            Some(dir.path().join(format!("{i}.png")))
        );
    }
    let materials = registry.iter::<MaterialAsset>();
    let (_, material) = materials
        .iter()
        .find(|(_, mat)| mat.albedo_tex.is_some())
        .context("missing textured material")?;
    assert_eq!(material.alpha_cutoff, 0.3);
    assert_eq!(
        registry.get(material.albedo_tex.unwrap()).unwrap().rgba8,
        samples[3].2
    );
    let direct = load_image_texture(&registry, "direct", &dir.path().join("3.png"), false)?;
    let direct = registry.get(direct).unwrap();
    assert!(!direct.srgb);
    assert_eq!(direct.rgba8, samples[3].2);
    Ok(())
}

#[test]
fn malformed_decoded_gltf_images_never_publish_a_partial_batch() -> Result<()> {
    let reg = AssetRegistry::new();
    let doc = gltf::Gltf::from_slice(
        br#"{"asset":{"version":"2.0"},"images":[{"uri":"first.png"},{"uri":"bad.png"}]}"#,
    )?
    .document;
    let ctx = GltfContext {
        registry: &reg,
        prefix: "broken",
        path: Path::new("broken.gltf"),
        doc: &doc,
    };
    let first = Data {
        pixels: vec![10, 20, 30, 255],
        format: Format::R8G8B8A8,
        width: 1,
        height: 1,
    };
    for (format, size, bytes) in [
        (Format::R8G8B8, 65_536, 0),
        (Format::R32G32B32A32FLOAT, u32::MAX, 1),
        (Format::R8G8B8A8, 1, 3),
        (Format::R16, 1, 3),
    ] {
        let bad = Data {
            pixels: vec![0; bytes],
            format,
            width: size,
            height: size,
        };
        let error = import_gltf_textures(&ctx, vec![first.clone(), bad])
            .err()
            .context("malformed image was published")?;
        assert!(format!("{error:#}").contains("glTF image 1 in broken.gltf"));
        assert_eq!(reg.revision(), 0);
    }

    // A retry moves the original RGBA allocation all the way to the registry.
    let pixels = first.pixels.as_ptr();
    import_gltf_textures(&ctx, vec![first.clone(), first])?;
    let id = engine_core::AssetId::from_path("broken::tex::1");
    let tex = reg.get(AssetHandle::<TextureAsset>::new(id)).unwrap();
    assert_eq!(tex.rgba8.as_ptr(), pixels);
    assert_eq!(tex.rgba8, [10, 20, 30, 255]);
    Ok(())
}
