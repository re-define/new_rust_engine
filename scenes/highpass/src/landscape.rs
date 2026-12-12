use super::*;
use engine_assets::{
    MeshAsset, PhysicsProxyAsset, ShadingModel,
    gltf_loader::{load_gltf_scene, load_image_texture},
    load_clod_v2, skin_foliage_mesh_in_bounds,
};
use engine_render_core::modules::PcgMode;
use engine_world::ChunkBlueprint;
use glam::{IVec3, Mat4};
use std::collections::BTreeMap;

fn tiled(reg: &AssetRegistry, label: &str, uv: [f32; 2]) -> AssetId {
    let mut m = primitives::unit_cube();
    for p in &mut m.uvs {
        p[0] *= uv[0];
        p[1] *= uv[1];
    }
    reg.insert_named(label, m).id
}
fn solid(reg: &AssetRegistry, label: &str, size: Vec3) -> AssetId {
    reg.insert_named(
        label,
        PhysicsProxyAsset {
            name: label.into(),
            shape: ColliderShape::Box {
                half_extents: (size * 0.5).to_array(),
            },
            mass: 0.,
            friction: 0.7,
            restitution: 0.,
        },
    )
    .id
}
fn bounds(m: &MeshAsset) -> (Vec3, Vec3) {
    m.positions.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), &v| {
            let p = Vec3::from_array(v);
            (lo.min(p), hi.max(p))
        },
    )
}
pub fn build(engine: &mut SceneBuilder, assets: &Path) -> Result<()> {
    let reg = engine.assets();
    let texture = |name: &str, normal: bool| {
        load_image_texture(
            &reg,
            name,
            &assets.join("kovir/textures").join(name),
            !normal,
        )
    };
    let stone = reg
        .insert_named(
            "Sandstone",
            MaterialAsset {
                name: "Sandstone".into(),
                albedo_tex: Some(texture("medieval_blocks_05/diffuse.jpg", false)?),
                normal_tex: Some(texture("medieval_blocks_05/nor_gl.jpg", true)?),
                roughness: 0.8,
                ..Default::default()
            },
        )
        .id;
    let soil = reg
        .insert_named(
            "Leaf litter",
            MaterialAsset {
                name: "Leaf litter".into(),
                albedo_tex: Some(texture("forest_ground_04/diffuse.jpg", false)?),
                roughness: 0.94,
                ..Default::default()
            },
        )
        .id;
    let brass = paint(&reg, "Sunlit sandstone", [0.63, 0.49, 0.30, 1.], 0.13);
    let bark = paint(&reg, "Cedar bark", [0.16, 0.072, 0.037, 1.], 0.);
    let needles = paint(&reg, "Pine needles", [0.042, 0.142, 0.086, 1.], 0.);
    let road = tiled(&reg, "Paving", [5., 12.]);
    let ground = tiled(&reg, "Valley floor", [8., 8.]);
    let cube = tiled(&reg, "Trim", [1., 1.]);
    let load = |name: &str| -> Result<MeshAsset> { Ok(load_clod_v2(&assets.join(name))?.mesh) };
    let mut wood = load("citadel/imperial_pine_wood.clod")?;
    let mut canopy = load("citadel/imperial_pine_canopy.clod")?;
    let (a, b) = bounds(&wood);
    let (c, d) = bounds(&canopy);
    let lo = a.min(c);
    let hi = b.max(d);
    let radius = lo.abs().max(hi.abs());
    let r = radius.x.hypot(radius.z);
    for m in [&mut wood, &mut canopy] {
        skin_foliage_mesh_in_bounds(m, lo.y, hi.y, r);
    }
    let pine = [
        (reg.insert_named("Pine trunk", wood).id, bark),
        (reg.insert_named("Pine crown", canopy).id, needles),
    ];
    let arch = load("citadel/corinthian_arch.clod")?;
    let (amin, amax) = bounds(&arch);
    let arch = reg.insert_named("Gatehouse", arch).id;
    let rock = load("environments/boulder_01/boulder_01.clod")?;
    let (rmin, rmax) = bounds(&rock);
    let rock = reg.insert_named("Granite", rock).id;
    let crates = load_gltf_scene(
        &reg,
        "Cargo",
        &assets.join("kovir/models/wooden_crate_01/wooden_crate_01_1k.gltf"),
        ShadingModel::Pbr,
    )?;
    let tags = T::VISIBLE | T::SPATIALLY_LOADED | T::CAST_SHADOW;
    let mut cells = BTreeMap::<(i32, i32), ChunkBlueprint>::new();
    let size = engine.world().config().chunk_size_m;
    let mut add = |row: EntitySpawnDesc, far: bool| {
        let c = engine_world::streaming::chunk_coord(row.world_position, size);
        let bp = cells.entry((c.z, c.x)).or_insert_with(|| ChunkBlueprint {
            coord: IVec3::new(c.x, 0, c.z),
            ..Default::default()
        });
        if far {
            let mut proxy = row.clone();
            proxy.tags = T::VISIBLE | T::HLOD_PROXY | T::SPATIALLY_LOADED | T::CAST_SHADOW;
            proxy.physics_proxy = AssetId::INVALID;
            bp.proxy_entities.push(proxy);
        }
        bp.detail_entities.push(row);
    };
    let pattern: Option<&dyn engine_procgen::PointPattern> =
        match engine.render_config().options.pcg {
            PcgMode::Scatter => Some(&engine_procgen::Scatter),
            PcgMode::Grid => Some(&engine_procgen::Grid),
            PcgMode::Off => None,
        };
    let mut rng = super::random::Lcg::new(711);
    let road_size = Vec3::new(12., 0.32, size);
    let deck = solid(&reg, "Deck collision", road_size);
    let piece = |p: Vec3, scale: Vec3, mesh, material| EntitySpawnDesc {
        mesh,
        material,
        tags,
        scale,
        world_position: p.as_dvec3(),
        ..Default::default()
    };
    for z in -8..16 {
        let cz = (z as f32 + 0.5) * size;
        add(
            EntitySpawnDesc {
                tags: tags | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
                physics_proxy: deck,
                ..piece(Vec3::new(0., -0.16, cz), road_size, road, stone)
            },
            true,
        );
        for k in [-1., 1.] {
            add(
                piece(
                    Vec3::new(k * 5.8, 0.048, cz),
                    Vec3::new(0.32, 0.1, size),
                    cube,
                    brass,
                ),
                true,
            );
        }
        if z % 2 == 0 {
            let s = 16. / (amax.x - amin.x).max(0.01);
            add(
                EntitySpawnDesc {
                    tags: tags | T::CLUSTER_LOD,
                    ..piece(
                        Vec3::new(-0.5 * (amin.x + amax.x) * s, -amin.y * s, cz + 6.),
                        Vec3::splat(s),
                        arch,
                        brass,
                    )
                },
                true,
            );
        }
        for x in -5..5 {
            let cx = (x as f32 + 0.5) * size;
            add(
                piece(
                    Vec3::new(cx, -0.52, cz),
                    Vec3::new(size, 0.8, size),
                    ground,
                    soil,
                ),
                true,
            );
            if let Some(pattern) = pattern {
                for i in 0..16 {
                    let ix = i % 4;
                    let iz = i / 4;
                    let [u, v] = pattern.offset([ix, iz], [rng.next_f32(), rng.next_f32()]);
                    let px = cx + ((ix as f32 + u) * 0.25 - 0.5) * size;
                    let pz = cz + ((iz as f32 + v) * 0.25 - 0.5) * size;
                    if px.abs() < 9. {
                        continue;
                    }
                    let rot = Quat::from_rotation_y(rng.range(0., std::f32::consts::TAU));
                    if i % 5 == 1 {
                        let s =
                            (rng.range(1.2, 3.3) + px.abs() * 0.07) / (rmax.y - rmin.y).max(0.05);
                        add(
                            EntitySpawnDesc {
                                rotation: rot,
                                tags: tags | T::CLUSTER_LOD,
                                ..piece(
                                    Vec3::new(px, -rmin.y * s - 0.47, pz),
                                    Vec3::splat(s),
                                    rock,
                                    stone,
                                )
                            },
                            true,
                        );
                    } else {
                        let s = rng.range(5., 14.) / (hi.y - lo.y).max(0.05);
                        for (mesh, mat) in pine {
                            add(
                                EntitySpawnDesc {
                                    rotation: rot,
                                    tags: tags | T::WIND_ANIMATED | T::CLUSTER_LOD,
                                    ..piece(
                                        Vec3::new(px, -lo.y * s - 0.22, pz),
                                        Vec3::splat(s),
                                        mesh,
                                        mat,
                                    )
                                },
                                false,
                            );
                        }
                    }
                }
            }
        }
        for (j, k) in [-1., 1.].into_iter().enumerate() {
            for n in 0..3 {
                let base = Mat4::from_translation(Vec3::new(
                    k * 6.8,
                    -0.12,
                    cz + (n as f32) * 1.7 + j as f32 * 4.,
                )) * Mat4::from_rotation_y(rng.range(-0.48, 0.48));
                for part in &crates.instances {
                    let (s, q, t) = (base * part.transform).to_scale_rotation_translation();
                    add(
                        EntitySpawnDesc {
                            rotation: q,
                            ..piece(t, s, part.mesh.id, part.material.id)
                        },
                        false,
                    );
                }
            }
        }
    }
    for (z, h, d) in super::traffic::GATES {
        let scale = Vec3::new(10., h, d);
        let proxy = solid(&reg, &format!("Parapet {z}"), scale);
        add(
            EntitySpawnDesc {
                physics_proxy: proxy,
                tags: T::SPATIALLY_LOADED | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
                world_position: Vec3::new(0., h * 0.5, z).as_dvec3(),
                ..Default::default()
            },
            false,
        );
        // Keep the collision volume intact. Stone and trim have distinct exterior surfaces.
        let trim = 0.07;
        let wall = h - trim;
        add(
            piece(
                Vec3::new(0., wall * 0.5, z),
                Vec3::new(10., wall, d),
                road,
                stone,
            ),
            false,
        );
        add(
            piece(
                Vec3::new(0., h - trim * 0.5, z),
                Vec3::new(10.04, trim, d + 0.08),
                cube,
                brass,
            ),
            false,
        );
    }
    for bp in cells.into_values() {
        engine.world().register_chunk_blueprint(bp);
    }
    Ok(())
}
