use super::*;
use engine_sim::{authoring::FOLIAGE_BONE_COUNT, scene::SceneRegistry};
use glam::DVec3;
use std::collections::HashMap;

fn check_binding(mesh: &MeshAsset) {
    botany::assert_geometry(mesh);
    assert!(mesh.has_skin_stream(), "{}", mesh.name);
    let mut moving = false;
    for ((p, joints), weights) in mesh.positions.iter().zip(&mesh.joints).zip(&mesh.weights) {
        assert!(joints.iter().all(|&j| usize::from(j) < FOLIAGE_BONE_COUNT));
        assert!((weights.iter().sum::<f32>() - 1.).abs() < 1e-5);
        let anchored = joints.iter().zip(weights).all(|(&j, &w)| j == 0 || w == 0.);
        assert!(p[1] > 0. || anchored, "sliding root on {}", mesh.name);
        moving |= !anchored;
    }
    assert!(moving, "unbound branches on {}", mesh.name);
}

fn check_plant_library(assets: &AssetRegistry) {
    let bindings = assets.iter::<FoliageGeometry>();
    assert_eq!(
        bindings.len(),
        12,
        "four trees with two parts and four ground covers"
    );
    for (base, binding) in bindings {
        let full = assets.get(AssetHandle::<MeshAsset>::new(base.id)).unwrap();
        let reduced = assets
            .get(AssetHandle::<MeshAsset>::new(binding.ray_mesh))
            .unwrap();
        check_binding(&full);
        check_binding(&reduced);
        assert_eq!(reduced.bounds_center, full.bounds_center);
        assert_eq!(reduced.bounds_radius, full.bounds_radius);
        assert!(full.indices.len() > reduced.indices.len());
        assert_eq!(binding.canopy_height_m != 0, full.name.ends_with("-crown"));
        if let Some(species) = full.name.strip_suffix("-crown") {
            assert!(full.indices.len() / 3 > 400_000, "{species}");
            for mesh in [&full, &reduced] {
                assert!(mesh.flags.contains(MeshFlags::ALLOW_VOXEL_FALLBACK));
                assert!(mesh.bake_surface.is_some());
            }
            let id = AssetId::from_path(&format!("forest/mat/{species}-spray"));
            let mat = assets.get(AssetHandle::<MaterialAsset>::new(id)).unwrap();
            assert_eq!(mat.alpha_cutoff, 0.);
            let shadow = assets
                .get(AssetHandle::<MaterialAsset>::new(binding.ray_material))
                .unwrap();
            let tex = assets.get(shadow.albedo_tex.unwrap()).unwrap();
            let covered = tex
                .rgba8
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] > 0)
                .count();
            let total = (tex.width * tex.height) as usize;
            // Guard against an edge-on projection and an opaque rectangular card.
            assert!(
                (total / 12..total * 3 / 4).contains(&covered),
                "{species}: {covered}/{total}"
            );
        }
    }
}

#[test]
fn forest_population_and_streaming_round_trip() -> Result<()> {
    let mut registry = SceneRegistry::default();
    crate::register(&mut registry)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scene = registry.open(root.join("../forest"))?;
    let (mut ctx, clock) = scene.build_cpu(&root.join("../../assets"), 0, None)?;
    assert_eq!(clock.cycle_seconds, 0.);
    assert!((clock.sky)(clock.hour as f32).true_sun_dir.y > 0.);

    check_plant_library(&ctx.assets);
    let world = &mut ctx.world;
    let mut meshes = std::collections::HashSet::new();
    let cells = world.blueprints().len();
    assert_eq!(cells, 400);
    assert_eq!(cells * TREES, 300_000);
    for (&coord, source) in world.blueprints() {
        let page = source.blueprint(coord)?.fast_geo.expect("forest cell");
        page.validate()?;
        assert_eq!(page.coord, coord);
        assert!(page.instances.is_empty());
        let mut stems = HashMap::new();
        let mut crowns = HashMap::new();
        for cluster in &page.clusters {
            let key = ctx.assets.record::<MeshAsset>(cluster.mesh).unwrap().key;
            let (species, parts) = if let Some(name) = key.strip_suffix("-wood") {
                (name, &mut stems)
            } else if let Some(name) = key.strip_suffix("-crown") {
                (name, &mut crowns)
            } else {
                continue;
            };
            assert!(
                cluster.tags.contains(T::WIND_ANIMATED | T::CAST_SHADOW),
                "{key}"
            );
            if meshes.insert(cluster.mesh) {
                assert!(
                    ctx.assets
                        .get(AssetHandle::<FoliageGeometry>::new(cluster.mesh))
                        .is_some()
                );
            }
            let species = AssetId::from_path(species);
            cluster.transforms.for_each_world(|_, root, rot, scale, _| {
                let p = root.as_vec3();
                assert_eq!(world.chunk_coord_for_pos(root), coord);
                assert!(!in_clearing(p.x, p.z));
                assert!((p.y - terrain::ground(p.x, p.z).y).abs() < 0.0005);
                let location = [p.x.to_bits(), p.z.to_bits()];
                let pose = (species, p.y, rot, scale);
                assert!(
                    parts.insert(location, pose).is_none(),
                    "overlapping roots in {coord:?}"
                );
            });
        }
        assert_eq!(stems.len(), TREES);
        assert_eq!(stems, crowns);
    }
    assert_eq!(meshes.len(), 8);

    let (start, _) = scene.sample_camera(0.);
    let here = world.chunk_coord_for_pos(start);
    let stats = world.update_streaming(start)?;
    assert!(stats.fast_geo_pages > 0 && (stats.fast_geo_pages as usize) < cells);
    let first = world.fast_geo_page(here, 0).unwrap().clone();
    let away = DVec3::new(940., 30., -770.);
    world.update_streaming(away)?;
    assert!(world.fast_geo_page(here, 0).is_none());
    assert!(
        world
            .fast_geo_page(world.chunk_coord_for_pos(away), 0)
            .is_some()
    );
    world.update_streaming(start)?;
    let restored = world.fast_geo_page(here, 0).unwrap();
    assert!(Arc::ptr_eq(&first, restored));
    Ok(())
}
