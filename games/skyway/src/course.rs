//! All playable geometry is authored once. Cooked runs resolve the same mesh,
//! material and collider ids, then let the scene package mount its catalog.
use EntityTags as T;
use anyhow::{Result, ensure};
use engine_assets::{PhysicsProxyAsset, primitives};
use engine_sim::{SceneBuilder, authoring::*};
use glam::{DVec3, IVec3, Quat, Vec3};

pub const LAST: i32 = 8;
pub const TILE: f64 = 12.;
pub const LEG_METERS: f64 = TILE * LAST as f64;
pub const ROUTE_METERS: f32 = (2. * LEG_METERS) as f32;
pub const DECK: &str = "deck/";
const WIDTH: f32 = 6.;
const LIP: f32 = 1.;
const POST: [f32; 3] = [0.5, 5., 0.6];
const BEAM: [f32; 3] = [6.35, 0.4, 0.76];
const LEDGE: [f32; 3] = [1.55, 1.5, 2.6];
const WALL: [f32; 3] = [0.38, 4., 4.2];
const LOW_BAR: [f32; 3] = [1.65, 0.45, 2.2];
const RAMP: [f32; 3] = [1.55, 0.2, 4.];

pub fn center(index: i32) -> DVec3 {
    DVec3::new(6., 0., 6. - TILE * f64::from(index))
}

pub fn sun() -> Vec3 {
    Vec3::new(-0.65, 0.78, -0.34).normalize()
}

fn paving() -> TextureAsset {
    // One repeat per deck. Large patterns survive distant mips. Fine joints
    // make anisotropy and virtual-texture residency visible near the camera.
    let mut rgba = Vec::with_capacity(1024 * 1024 * 4);
    for v in 0..1024 {
        for u in 0..1024 {
            let rgba8 = if (u - 512i32).abs() < 9 && v % 256 < 144 {
                [244, 218, 152, 255]
            } else if u % 128 < 3 || v % 64 < 2 {
                [74, 99, 105, 255]
            } else if (u / 128 + v / 64) % 2 == 0 {
                [175, 197, 201, 255]
            } else {
                [166, 188, 193, 255]
            };
            rgba.extend_from_slice(&rgba8);
        }
    }
    TextureAsset::new("relay/paving", 1024, 1024, true, rgba)
}

struct Kit {
    cube: AssetId,
    dome: AssetId,
    paving: AssetId,
    shell: AssetId,
    blue: AssetId,
    gold: AssetId,
    glass: AssetId,
    base: AssetId,
    deck: [AssetId; 2],
    pillar: AssetId,
    beam: AssetId,
    ledge: AssetId,
    wall: AssetId,
    low_bar: AssetId,
    ramp: AssetId,
}

impl Kit {
    fn load(assets: &AssetRegistry) -> Self {
        let tex = assets.insert_named("relay/paving", paving());
        let mat = |id: &str, color: [f32; 4], roughness: f32, emissive| {
            let name = format!("relay/{id}");
            assets
                .insert_named(
                    &name,
                    MaterialAsset {
                        name: name.clone(),
                        base_color: color,
                        roughness,
                        emissive,
                        albedo_tex: (id == "floor").then_some(tex),
                        metallic: if id == "glass" { 0.56 } else { 0.06 },
                        ..Default::default()
                    },
                )
                .id
        };
        let proxy = |name: &str, size: Vec3| {
            assets
                .insert_named(
                    name,
                    PhysicsProxyAsset {
                        name: name.into(),
                        shape: ColliderShape::Box {
                            half_extents: (size * 0.5).to_array(),
                        },
                        mass: 0.,
                        friction: 0.72,
                        restitution: 0.,
                    },
                )
                .id
        };
        Self {
            cube: assets
                .insert_named("relay/cube", primitives::unit_cube())
                .id,
            dome: assets
                .insert_named("relay/dome", primitives::uv_sphere(80, 48))
                .id,
            paving: mat("floor", [0.95, 0.99, 1., 1.], 0.27, [0.; 3]),
            shell: mat("limestone", [0.81, 0.76, 0.66, 1.], 0.64, [0.; 3]),
            blue: mat("guide", [0.04, 0.73, 0.78, 1.], 0.32, [0.05, 1.22, 1.36]),
            gold: mat("lip", [1., 0.25, 0.04, 1.], 0.45, [1.7, 0.27, 0.03]),
            glass: mat("glass", [0.08, 0.25, 0.32, 1.], 0.19, [0.; 3]),
            base: mat("base", [0.05, 0.11, 0.18, 1.], 0.55, [0.; 3]),
            deck: [
                proxy("relay/full", Vec3::new(WIDTH, 0.6, TILE as f32)),
                proxy("relay/short", Vec3::new(WIDTH, 0.6, TILE as f32 - LIP)),
            ],
            pillar: proxy("relay/post", Vec3::from_array(POST)),
            beam: proxy("relay/beam", Vec3::from_array(BEAM)),
            ledge: proxy("relay/ledge", Vec3::from_array(LEDGE)),
            wall: proxy("relay/wall", Vec3::from_array(WALL)),
            low_bar: proxy("relay/low_bar", Vec3::from_array(LOW_BAR)),
            ramp: proxy("relay/ramp", Vec3::from_array(RAMP)),
        }
    }

    fn block(&self, material: AssetId, pos: DVec3, scale: [f32; 3]) -> EntitySpawnDesc {
        let scale = Vec3::from_array(scale);
        EntitySpawnDesc {
            world_position: pos,
            scale,
            bounds_radius: scale.length() * 0.5,
            mesh: self.cube,
            material,
            tags: T::SPATIALLY_LOADED | T::VISIBLE | T::CAST_SHADOW | T::CLUSTER_LOD,
            ..Default::default()
        }
    }

    fn collider(name: String, shape: AssetId, visual: &EntitySpawnDesc) -> EntitySpawnDesc {
        EntitySpawnDesc {
            name,
            world_position: visual.world_position,
            rotation: visual.rotation,
            bounds_radius: visual.bounds_radius,
            physics_proxy: shape,
            tags: T::SPATIALLY_LOADED | T::STATIC_COLLIDER | T::PHYSICS_CAPABLE,
            ..Default::default()
        }
    }

    fn segment(&self, i: i32) -> ChunkBlueprint {
        let mut cell = ChunkBlueprint {
            coord: IVec3::new(0, 0, -i),
            ..Default::default()
        };
        let pos = center(i);
        // Adjacent lips leave a 2 m opening at every other cell boundary.
        let offset = if i == 0 {
            0.
        } else if i % 2 == 1 {
            0.5
        } else {
            -0.5
        };
        let length = TILE as f32 - if i == 0 { 0. } else { LIP };
        let mid = pos + DVec3::new(0., -0.3, offset);
        // The same authored dimensions drive a horizon visual and a
        // cell-local gameplay collider. Never pop or double-draw the deck.
        let deck = self.block(self.paving, mid, [WIDTH, 0.6, length]);
        cell.detail_entities.push(Self::collider(
            format!("{DECK}{i}"),
            self.deck[usize::from(i != 0)],
            &deck,
        ));
        let skyline = &mut cell.shared_entities;
        skyline.push(deck);
        skyline.push(self.block(self.base, mid - DVec3::Y * 0.68, [5.6, 0.85, length]));
        skyline.push(self.block(self.shell, pos - DVec3::Y * 5., [3.5, 8., 4.]));
        if i != 0 {
            let edge = pos + DVec3::new(0., 0.016, -offset * 9.45);
            skyline.push(self.block(self.gold, edge, [5.9, 0.03, 0.42]));
        }
        let gate = if i == 0 || i == LAST {
            self.gold
        } else {
            self.blue
        };
        for s in [-1., 1.] {
            let line = mid + DVec3::new(2.85 * s, 0.31, 0.);
            skyline.push(self.block(self.blue, line, [0.15, 0.05, length]));
            if i % 2 == 0 {
                let base = pos + DVec3::X * (s * 2.68);
                let post = self.block(self.shell, base + DVec3::Y * 2.5, POST);
                cell.detail_entities.push(Self::collider(
                    format!("post/{i}/{s}"),
                    self.pillar,
                    &post,
                ));
                skyline.push(post);
                skyline.push(self.block(
                    gate,
                    base + DVec3::new(-0.26 * s, 2.5, 0.),
                    [0.06, 4.7, 0.3],
                ));
            }
        }
        if i % 2 == 0 {
            let beam = self.block(self.base, pos + DVec3::Y * 5.1, BEAM);
            cell.detail_entities
                .push(Self::collider(format!("beam/{i}"), self.beam, &beam));
            skyline.push(beam);
            skyline.push(self.block(gate, pos + DVec3::Y * 4.87, [5.3, 0.1, 0.44]));
            cell.detail_entities.push(EntitySpawnDesc {
                name: format!("beacon/{i}"),
                world_position: pos + DVec3::Y * 4.45,
                tags: T::LIGHT | T::SPATIALLY_LOADED,
                light: Some(
                    LightComponent::point([0.25, 0.9, 1.0], 28., 7., 0.35).with_casts_shadows(true),
                ),
                ..Default::default()
            });
        }
        self.side_lanes(&mut cell, i);
        cell
    }

    // Keep the centre line free for the original two-way route. The side
    // lanes use the same cell lifetime for the visual and its static proxy.
    fn side_lanes(&self, cell: &mut ChunkBlueprint, i: i32) {
        let origin = center(i);
        let mut add = |name, shape, material, offset: [f64; 3], size, slope| {
            let mut part = self.block(material, origin + DVec3::from(offset), size);
            part.rotation = Quat::from_rotation_x(slope);
            cell.detail_entities
                .push(Self::collider(format!("{name}/{i}"), shape, &part));
            cell.shared_entities.push(part);
        };
        if i % 2 == 0 && i < LAST {
            add("kick", self.wall, self.base, [-2.72, 2., -2.9], WALL, 0.);
            if i % 4 == 0 {
                add("climb", self.ledge, self.shell, [2., 0.75, -3.4], LEDGE, 0.);
                cell.shared_entities.push(self.block(
                    self.gold,
                    origin + DVec3::new(2., 1.48, -2.09),
                    [1.55, 0.055, 0.04],
                ));
            } else {
                add("ramp", self.ramp, self.shell, [2., 0.36, -3.1], RAMP, -0.23);
            }
        } else if i % 2 == 1 {
            add(
                "underpass",
                self.low_bar,
                self.base,
                [-2., 1.49, 1.5],
                LOW_BAR,
                0.,
            );
            add("kick", self.wall, self.shell, [-2.79, 2., 1.5], WALL, 0.);
            cell.shared_entities.push(self.block(
                self.blue,
                origin + DVec3::new(-2., 1.31, 1.5),
                [1.68, 0.05, 2.22],
            ));
        }
    }

    fn district(&self, x: i32, i: i32) -> ChunkBlueprint {
        let mut cell = ChunkBlueprint {
            coord: IVec3::new(x, 0, -i),
            ..Default::default()
        };
        let rows = &mut cell.shared_entities;
        let mid = center(i) + DVec3::X * (TILE * f64::from(x));
        rows.push(self.block(self.glass, mid - DVec3::Y * 9.4, [12., 0.6, 12.]));
        if x != 0 {
            let high =
                f64::from((i * 7 + x * 23).rem_euclid(11)) + 4. + 6. * f64::from(x.abs() - 1);
            let foot = mid - DVec3::Y * 9.;
            rows.push(self.block(
                self.shell,
                foot + DVec3::Y * (high / 2.),
                [8., high as f32, 11.96],
            ));
            for k in 1..(high as i32 / 2) {
                rows.push(self.block(
                    self.glass,
                    foot + DVec3::Y * f64::from(k * 2),
                    [8.22, 0.84, 11.4],
                ));
            }
            let roof = foot + DVec3::Y * high;
            rows.push(self.block(self.base, roof, [8.55, 0.55, 12.]));
            if (x + i).rem_euclid(3) == 0 {
                rows.push(EntitySpawnDesc {
                    mesh: self.dome,
                    bounds_radius: 4.4,
                    ..self.block(self.glass, roof, [3.9, 3.9, 3.9])
                });
            }
        }
        cell
    }
}

pub fn install(builder: &mut SceneBuilder<'_>) -> Result<()> {
    ensure!(
        f64::from(builder.world().config().chunk_size_m) == TILE,
        "relay grid must align with the course"
    );
    let kit = Kit::load(&builder.assets());
    if builder.needs_source_cells() {
        let mut cells = Vec::new();
        for i in -3..=LAST + 3 {
            for x in -3..=3 {
                let mut cell = kit.district(x, i);
                if x == 0 && (0..=LAST).contains(&i) {
                    let stage = kit.segment(i);
                    cell.shared_entities.extend(stage.shared_entities);
                    cell.detail_entities = stage.detail_entities;
                }
                cells.push(cell);
            }
        }
        builder.publish_cells(cells);
    }
    builder.world().spawn(EntitySpawnDesc {
        name: "Sun".into(),
        tags: T::PERSISTENT | T::LIGHT,
        rotation: LightComponent::aiming_rotation(-sun()),
        light: Some(
            LightComponent::directional([1., 0.9, 0.76], 8.4, 0.52, 0.08).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    Ok(())
}

/// Match the actual static coverage by authored deck position, independently
/// of the collider rows. Only requested by trace recording and CPU regression.
pub fn deck_mask<'a>(originals: impl Iterator<Item = &'a engine_assets::StaticPage>) -> u32 {
    let paving = AssetId::from_path("relay/floor");
    let mut mask = 0;
    for page in originals.filter(|p| p.material == paving) {
        for row in &page.rows {
            let mid = page.origin + row.center().as_dvec3();
            let index = ((center(0).z - mid.z) / TILE).round() as i32;
            if (0..=LAST).contains(&index) && mid.distance(center(index)) < 1. {
                mask |= 1 << index;
            }
        }
    }
    mask
}

pub fn visible_decks(world: &World) -> u32 {
    let Some(scene) = world.resource::<engine_world::static_scene::StaticScene>() else {
        return 0;
    };
    let Some(cut) = world.representation_selection() else {
        return 0;
    };
    deck_mask(
        cut.visible
            .iter()
            .flat_map(|&id| scene.page(id).source_ids().iter().map(|&i| scene.page(i))),
    )
}
