use super::*;
use engine_assets::primitives;
use engine_core::EntityTags as Tags;
use engine_world::{
    ChunkBlueprint, ChunkResidency, EntitySpawnDesc, RepresentationConfig, StreamingConfig,
    static_scene,
};
use glam::{DVec3, IVec3, Mat4};

#[test]
fn inventory_counts_each_source_once_across_streaming_and_destruction() -> anyhow::Result<()> {
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("cube", primitives::unit_cube());
    let tex = assets.insert_named("map", TextureAsset::new("map", 1, 1, true, vec![255; 4]));
    let mat = assets.insert_named(
        "paint",
        MaterialAsset {
            albedo_tex: Some(tex),
            detail_tex_a: Some(tex),
            ..Default::default()
        },
    );
    let rig = assets.insert_named(
        "rig",
        SkeletonAsset {
            name: "rig".into(),
            joint_names: vec!["Root".into()],
            parents: vec![None],
            inverse_bind_matrices: vec![Mat4::IDENTITY],
            bind_local_transforms: vec![Mat4::IDENTITY],
        },
    );
    let mut world = World::new(
        StreamingConfig {
            representation: Some(RepresentationConfig {
                leaf_m: 128.,
                levels: 2,
                aggregate_m: 128.,
                hysteresis_m: 8.,
                prewarm_m: 32.,
                max_error_px: 1.,
                warmup_frames: 0,
            }),
            loading_range_m: 32.,
            preload_margin_m: 128.,
            ..Default::default()
        },
        1,
    )?;
    let visual = EntitySpawnDesc {
        mesh: mesh.id,
        material: mat.id,
        tags: Tags::VISIBLE | Tags::SPATIALLY_LOADED,
        ..Default::default()
    };
    world.spawn(EntitySpawnDesc {
        tags: Tags::VISIBLE | Tags::PERSISTENT,
        ..visual.clone()
    })?;
    static_scene::install_cells(
        &mut world,
        &assets,
        [ChunkBlueprint {
            coord: IVec3::ZERO,
            shared_entities: vec![visual.clone()],
            detail_entities: vec![
                visual.clone(),
                EntitySpawnDesc {
                    name: "actor".into(),
                    skeleton: rig.id,
                    ..visual
                },
            ],
            ..Default::default()
        }],
    )?;
    assert_eq!(world.resource::<StaticScene>().unwrap().original_rows(), 1);
    let verify = |world: &World, actors| {
        let inventory = build_scene_asset_inventory(world, &assets, Path::new("."), &[]);
        let row = |id| inventory.iter().find(|r| r.id == id).unwrap();
        assert_eq!(row(mesh.id).usage_count, 3 + actors);
        assert_eq!(row(mat.id).usage_count, 3 + actors);
        assert_eq!(row(mesh.id).preview_material_id, Some(mat.id));
        assert_eq!(row(rig.id).usage_count, actors);
        assert_eq!(
            row(tex.id).usage_count,
            1,
            "one material using two texture slots"
        );
    };
    verify(&world, 1);
    world.update_streaming(-DVec3::X * 90.)?;
    assert_eq!(world.chunk_residency(IVec3::ZERO), ChunkResidency::Loaded);
    verify(&world, 1);
    world.update_streaming(DVec3::ZERO)?;
    assert_eq!(world.fast_geo_instance_count(), 1);
    verify(&world, 1);
    let actor = world.query::<SkeletonComponent>().next().unwrap().0;
    world.set_tags(actor, world.get_row(actor).unwrap().tags | Tags::MOVABLE);
    let destination = DVec3::X * 2200.;
    world.set_world_transform(actor, destination, glam::Quat::IDENTITY, None);
    world.update_streaming(DVec3::ZERO)?;
    assert!(!world.is_alive(actor));
    verify(&world, 1);
    world.update_streaming(-destination)?;
    verify(&world, 1);
    world.update_streaming(destination)?;
    verify(&world, 1);
    let actor = world.query::<SkeletonComponent>().next().unwrap().0;
    assert!(world.record_authored_destroyed(actor));
    verify(&world, 0);
    world.update_streaming(DVec3::splat(5000.))?;
    assert_eq!(world.chunk_residency(IVec3::ZERO), ChunkResidency::Unloaded);
    verify(&world, 0);
    Ok(())
}

#[test]
fn assembly_instances_and_flat_fast_geo_count_parts_by_asset_type() -> anyhow::Result<()> {
    use engine_assets::{AssemblyPartPlacement, NaniteAssemblyPart};
    use engine_world::FastGeoInstance;
    let assets = AssetRegistry::new();
    let mesh = assets.insert_named("shared", primitives::unit_cube());
    let a = assets.insert_named("shared", MaterialAsset::default());
    let b = assets.insert_named("alternate", MaterialAsset::default());
    let part = |material| NaniteAssemblyPart {
        name: "section".into(),
        mesh,
        material,
    };
    let assembly = assets.insert_named(
        "assembly",
        NaniteAssemblyAsset {
            name: "assembly".into(),
            parts: vec![part(a), part(b)],
            placements: [0, 0, 1]
                .into_iter()
                .map(|part_index| AssemblyPartPlacement {
                    part_index,
                    local_transform: Mat4::IDENTITY,
                    bone_index: 0,
                    tint: [1.; 4],
                })
                .collect(),
            bounds_radius: 1.,
        },
    );
    let mut world = World::new(StreamingConfig::default(), 1)?;
    world.spawn(EntitySpawnDesc {
        assembly: assembly.id,
        ..Default::default()
    })?;
    let mut page = FastGeoPage::new(IVec3::ZERO, 42);
    page.instances.push(FastGeoInstance {
        assembly: assembly.id,
        ..Default::default()
    });
    page.instances.extend(
        [FastGeoInstance {
            mesh: mesh.id,
            material: b.id,
            ..Default::default()
        }; 2],
    );
    world.mount_fast_geo_page(page.into());
    let inventory = build_scene_asset_inventory(&world, &assets, Path::new("."), &[]);
    let mesh_row = inventory
        .iter()
        .find(|r| r.category == AssetCategory::Mesh)
        .unwrap();
    assert_eq!(mesh_row.usage_count, 8);
    assert_eq!(mesh_row.preview_material_id, Some(a.id.min(b.id)));
    for id in [a.id, b.id] {
        let material = inventory
            .iter()
            .find(|r| r.category == AssetCategory::Material && r.id == id)
            .unwrap();
        assert_eq!(material.usage_count, 4);
    }
    Ok(())
}
