//! Afterlight. Blender owns prototypes, assemblies, district placement and lamps.
//! This scene owns the conversion into World cells and the sky simulation.
mod combat;
mod dispatch;
mod library;
mod sky;
mod traffic;

use anyhow::{Context, Result, ensure};
use engine_core::EntityTags as T;
use engine_sim::scene::{SceneBuilder, SceneClock, SceneRegistry};
use engine_world::{ChunkBlueprint, EntitySpawnDesc, LightComponent, LightKind};
use glam::{DVec3, IVec3, Quat, Vec3};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

/// Deterministic SplitMix64 PRNG step shared by traffic vehicles and urban pedestrians.
#[inline]
pub(crate) fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct District {
    version: u32,
    libraries: BTreeMap<String, BTreeMap<String, library::Source>>,
    materials: BTreeMap<String, library::Surface>,
    assemblies: BTreeMap<String, Group>,
    world: Group,
    shuttles: Vec<Shuttle>,
    walks: Vec<dispatch::Route>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    parts: Vec<(String, [f32; 3], f32, [f32; 3])>,
    lights: Vec<Lamp>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lamp {
    pos: [f32; 3],
    color: [f32; 3],
    power: f32,
    reach: f32,
    radius: f32,
    direction: Option<[f32; 3]>,
    cone: Option<f32>,
    length: Option<f32>,
    #[serde(default)]
    shadows: bool,
}

fn yup([x, y, z]: [f32; 3]) -> Vec3 {
    Vec3::new(x, z, -y)
}

#[derive(Clone, Copy)]
struct Pose {
    position: DVec3,
    rotation: Quat,
    scale: Vec3,
}
impl Pose {
    const IDENTITY: Self = Self {
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };
    fn at(self, offset: [f32; 3]) -> DVec3 {
        self.position + (self.rotation * (self.scale * yup(offset))).as_dvec3()
    }
    fn place(self, p: [f32; 3], yaw: f32, [x, y, z]: [f32; 3]) -> Result<Self> {
        let scale = self.scale * Vec3::new(x, z, y);
        ensure!(
            scale.is_finite() && scale.min_element() > 0. && yaw.is_finite() && yup(p).is_finite(),
            "invalid district transform"
        );
        ensure!(
            yaw == 0. || (self.scale.x - self.scale.z).abs() < 1e-4,
            "sheared assembly"
        );
        Ok(Self {
            position: self.at(p),
            rotation: (self.rotation * Quat::from_rotation_y(yaw.to_radians())).normalize(),
            scale,
        })
    }
}

impl Lamp {
    fn spawn(&self, pose: Pose) -> Result<EntitySpawnDesc> {
        let scale = pose.scale.max_element();
        let range = self.reach * scale;
        let radius = self.radius * scale;
        let direction = pose.rotation * yup(self.direction.unwrap_or([0., 0., -1.]));
        ensure!(
            range > 0. && radius > 0. && direction.length_squared() > 1e-6 && self.power >= 0.,
            "invalid light"
        );
        let kind = if let Some(length) = self.length {
            LightKind::TubeArea {
                length: length * scale,
                range,
                radius,
            }
        } else if let Some(cone) = self.cone {
            LightKind::Spot {
                range,
                radius,
                inner_cone_deg: cone * 0.58,
                outer_cone_deg: cone,
            }
        } else {
            LightKind::Point { range, radius }
        };
        Ok(EntitySpawnDesc {
            world_position: pose.at(self.pos),
            tags: T::LIGHT | T::SPATIALLY_LOADED,
            rotation: LightComponent::aiming_rotation(direction),
            light: Some(LightComponent {
                kind,
                color: self.color,
                intensity: self.power * scale * scale,
                casts_shadows: self.shadows,
            }),
            bounds_radius: range,
            ..Default::default()
        })
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Inventory {
    pub models: usize,
    pub unique_triangles: u64,
    pub rows: usize,
    pub instanced_triangles: u64,
    pub lamps: usize,
    pub local_casters: usize,
    pub cells: usize,
}
#[derive(Default)]
struct Cells {
    tiles: BTreeMap<(i32, i32), ChunkBlueprint>,
    edge: f64,
    inventory: Inventory,
}
impl Cells {
    fn at(&mut self, pos: DVec3) -> &mut ChunkBlueprint {
        let x = (pos.x / self.edge).floor() as i32;
        let z = (pos.z / self.edge).floor() as i32;
        self.tiles.entry((x, z)).or_insert_with(|| ChunkBlueprint {
            coord: IVec3::new(x, 0, z),
            ..Default::default()
        })
    }
}

fn expand(
    source: &District,
    library: &library::Library,
    group: &Group,
    pose: Pose,
    depth: u32,
    emit: &mut impl FnMut(EntitySpawnDesc, bool, usize) -> Result<()>,
) -> Result<()> {
    ensure!(depth <= 12, "invalid recursive assembly");
    for (key, p, yaw, scale) in &group.parts {
        let placement = pose.place(*p, *yaw, *scale)?;
        if let Some(sub) = source.assemblies.get(key) {
            expand(source, library, sub, placement, depth + 1, emit)?;
            continue;
        }
        let model = library
            .get(key)
            .with_context(|| format!("missing model {key}"))?;
        ensure!(model.rig.is_none(), "skinned model {key} needs an actor");
        for part in &model.parts {
            emit(
                EntitySpawnDesc {
                    world_position: placement.position,
                    rotation: placement.rotation,
                    scale: placement.scale,
                    mesh: part.mesh,
                    material: part.material,
                    tags: part.tags,
                    bounds_radius: 0.,
                    ..Default::default()
                },
                model.horizon,
                part.triangles,
            )?;
        }
    }
    for lamp in &group.lights {
        emit(lamp.spawn(pose)?, false, 0)?;
    }
    Ok(())
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Shuttle {
    assembly: String,
    pos: [f32; 3],
    speed: f64,
    limit: f64,
}

impl Shuttle {
    fn offset(&self, seconds: f64) -> f64 {
        // Reflect the train about both termini. Even an arbitrary time jump
        // preserves car spacing and cannot send it outside the guideway.
        let x = f64::from(self.pos[0]);
        let u = (x + self.limit + self.speed * seconds).rem_euclid(4. * self.limit);
        self.limit - (u - 2. * self.limit).abs() - x
    }
}

fn run_transit(
    builder: &mut SceneBuilder,
    doc: &District,
    library: &library::Library,
) -> Result<Inventory> {
    let mut fleet = Vec::new();
    let mut info = Inventory::default();
    for line in &doc.shuttles {
        let collection = doc
            .assemblies
            .get(&line.assembly)
            .context("train collection")?;
        let pose = Pose::IDENTITY.place(line.pos, 0., [1.; 3])?;
        ensure!(
            line.limit.is_finite() && line.limit > pose.position.x.abs() && line.speed.is_finite(),
            "invalid rail span"
        );
        let mut cars = Vec::new();
        expand(
            doc,
            library,
            collection,
            pose,
            0,
            &mut |mut desc, _, triangles| {
                desc.tags.remove(T::SPATIALLY_LOADED);
                desc.tags |= T::MOVABLE | T::PERSISTENT;
                info.record(&desc, triangles);
                let (pos, rot) = (desc.world_position, desc.rotation);
                cars.push((builder.world().spawn(desc)?, pos, rot));
                Ok(())
            },
        )?;
        fleet.push((line.clone(), cars));
    }
    use engine_sim::{GraphProduct, GraphSystem, wprod, wsys};
    builder.world_graph().add(
        engine_sim::SystemSpec::new("AfterlightTransit")
            .after(&[wsys::StreamingCommit::NAME])
            .before(&[wsys::PreSimulation::NAME])
            .reads(&[wprod::FrameTime::NAME])
            .writes(&["TransitTransform"]),
        move |_, ctx, cmd| {
            if ctx.time.input.game_s() == 0. {
                return;
            }
            for (line, cars) in &fleet {
                let delta = DVec3::X * line.offset(ctx.time.game_end_s);
                for &(entity, rest, rot) in cars {
                    cmd.transform(entity, rest + delta, rot, None);
                }
            }
        },
    );
    Ok(info)
}

impl Inventory {
    fn record(&mut self, row: &EntitySpawnDesc, tris: usize) {
        if let Some(light) = &row.light {
            self.lamps += 1;
            self.local_casters += usize::from(light.casts_shadows);
        } else {
            self.rows += 1;
            self.instanced_triangles += tris as u64;
        }
    }
}

pub fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("afterlight", build, |p| p)?;
    registry.register("afterlight-combat", build_combat, |p| p)
}

fn collect_parked_cabs(
    source: &District,
    group: &Group,
    pose: Pose,
    depth: u32,
    out: &mut Vec<traffic::ParkedObstacle>,
) -> Result<()> {
    ensure!(depth <= 12, "invalid recursive assembly");
    for (key, p, yaw, scale) in &group.parts {
        let placement = pose.place(*p, *yaw, *scale)?;
        if key == "NightCab" || key == "FireflyEV" {
            out.push(traffic::ParkedObstacle {
                x: placement.position.x,
                z: placement.position.z,
            });
            continue;
        }
        if let Some(sub) = source.assemblies.get(key) {
            collect_parked_cabs(source, sub, placement, depth + 1, out)?;
        }
    }
    Ok(())
}

fn build(builder: &mut SceneBuilder, assets: &Path, count: usize) -> Result<SceneClock> {
    let root = assets.join("afterlight");
    let path = root.join("district.json");
    let doc: District = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
    )?;
    ensure!(doc.version == 1, "unsupported district version");
    let library = library::load(&root, &builder.assets(), &doc.libraries, &doc.materials)?;
    let mut vehicles = run_transit(builder, &doc, &library)?;
    let board = std::sync::Arc::new(traffic::TrafficBoard::default());
    let mut parked = Vec::new();
    collect_parked_cabs(&doc, &doc.world, Pose::IDENTITY, 0, &mut parked)?;
    // Scale city vehicle fleet with active scene scale (0 when --npcs 0 minimal mode, otherwise 320).
    let vehicle_count = if count == 0 {
        0
    } else {
        traffic::DEFAULT_VEHICLE_COUNT
    };
    traffic::install(
        builder,
        &library,
        parked,
        std::sync::Arc::clone(&board),
        vehicle_count,
        &mut vehicles,
    )?;
    dispatch::install(
        builder,
        &root,
        &library,
        &doc.walks,
        board,
        count,
        &mut vehicles,
    )?;
    if builder.needs_source_cells() {
        let mut cells = Cells {
            edge: builder.world().config().chunk_size_m as f64,
            ..Default::default()
        };
        cells.inventory = vehicles;
        expand(
            &doc,
            &library,
            &doc.world,
            Pose::IDENTITY,
            0,
            &mut |row, horizon, tris| {
                cells.inventory.record(&row, tris);
                let tile = cells.at(row.world_position);
                if horizon {
                    tile.shared_entities.push(row);
                } else {
                    tile.detail_entities.push(row);
                }
                Ok(())
            },
        )?;
        let mut info = cells.inventory;
        info.models = library.len();
        info.cells = cells.tiles.len();
        info.unique_triangles = library
            .values()
            .flat_map(|model| &model.parts)
            .map(|p| p.triangles as u64)
            .sum();
        println!(
            "Afterlight     {} models | {} unique triangles | {} instances, {} source triangles | {} lamps ({} shadowed) in {} cells",
            info.models,
            info.unique_triangles,
            info.rows,
            info.instanced_triangles,
            info.lamps,
            info.local_casters,
            info.cells
        );
        builder.world().insert_resource(info);
        builder.publish_cells(cells.tiles.into_values());
    }
    sky::install(builder)
}

fn build_combat(builder: &mut SceneBuilder, assets: &Path, _count: usize) -> Result<SceneClock> {
    let root = assets.join("afterlight");
    let path = root.join("district.json");
    let doc: District = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
    )?;
    ensure!(doc.version == 1, "unsupported district version");
    let library = library::load(&root, &builder.assets(), &doc.libraries, &doc.materials)?;
    let mut vehicles = run_transit(builder, &doc, &library)?;
    combat::install(builder, &root, &library, &mut vehicles)?;
    if builder.needs_source_cells() {
        let mut cells = Cells {
            edge: builder.world().config().chunk_size_m as f64,
            ..Default::default()
        };
        cells.inventory = vehicles;
        expand(
            &doc,
            &library,
            &doc.world,
            Pose::IDENTITY,
            0,
            &mut |row, horizon, tris| {
                cells.inventory.record(&row, tris);
                let tile = cells.at(row.world_position);
                if horizon {
                    tile.shared_entities.push(row);
                } else {
                    tile.detail_entities.push(row);
                }
                Ok(())
            },
        )?;
        let mut info = cells.inventory;
        info.models = library.len();
        info.cells = cells.tiles.len();
        info.unique_triangles = library
            .values()
            .flat_map(|model| &model.parts)
            .map(|p| p.triangles as u64)
            .sum();
        println!(
            "Afterlight Combat | {} models | {} instances | UE6 Niagara VFX Arena ready",
            info.models, info.rows
        );
        builder.world().insert_resource(info);
        builder.publish_cells(cells.tiles.into_values());
    }
    sky::install(builder)
}
