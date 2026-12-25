//! Kovir · Valdrest Fjord scene crate (inspired by The Witcher 4 UE 5.6 tech demo).
//! Blender owns terrain chunks, 3D conifer forest, Valdrest harbor architecture, rigs, and MotionBanks.
mod actors;
mod library;
mod procgen;
mod sky;

use anyhow::{Context, Result, ensure};
use engine_core::EntityTags as T;
use engine_runtime::scene::{SceneBuilder, SceneClock, SceneRegistry};
use engine_world::{ChunkBlueprint, EntitySpawnDesc, LightComponent, LightKind};
use glam::{DVec3, IVec3, Quat, Vec3};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    libraries: BTreeMap<String, BTreeMap<String, library::Source>>,
    materials: BTreeMap<String, library::Surface>,
    assemblies: BTreeMap<String, Group>,
    world: Group,
    rides: Vec<actors::Ride>,
    walks: Vec<actors::WalkRoute>,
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
            scale.is_finite() && scale.min_element() > 0.0 && yaw.is_finite(),
            "invalid kovir transform"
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
        let direction = pose.rotation * yup(self.direction.unwrap_or([0.0, 0.0, -1.0]));
        let kind = if let Some(cone) = self.cone {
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
    source: &Manifest,
    library: &library::Library,
    group: &Group,
    pose: Pose,
    depth: u32,
    emit: &mut impl FnMut(EntitySpawnDesc, bool, usize) -> Result<()>,
) -> Result<()> {
    ensure!(depth <= 12, "recursive assembly");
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
                    bounds_radius: 0.0,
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

pub fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("kovir", build, |p| p)
}

fn build(builder: &mut SceneBuilder, assets: &Path, count: usize) -> Result<SceneClock> {
    let root = assets.join("kovir");
    let path = root.join("kovir.json");
    let doc: Manifest = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
    )?;
    ensure!(doc.version == 1, "unsupported kovir manifest version");
    let library = library::load(&root, &builder.assets(), &doc.libraries, &doc.materials)?;
    let mut actor_info = Inventory::default();
    actors::install(
        builder,
        &root,
        &library,
        &doc.rides,
        &doc.walks,
        count,
        &mut actor_info,
    )?;
    if builder.needs_source_cells() {
        let mut cells = Cells {
            edge: builder.world().config().chunk_size_m as f64,
            inventory: actor_info,
            ..Default::default()
        };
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
            "Kovir          {} models | {} unique triangles | {} instances, {} source triangles | {} lamps ({} shadowed) in {} cells",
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
    procgen::install(builder, &doc, &library)?;

    // Register UE6-modeled systematic RVT (`512m × 512m`, `8192²`) caching the 4-layer triplanar
    // Valdrest Fjord mountain terrain into O(1) lookups + zero-overdraw muddy forest trail ruts!
    let mut rvt_world = engine_render_core::RvtWorld::new();
    let rvt_vol = rvt_world.register_volume(engine_render_core::RvtVolumeDesc {
        name: "KovirFjordRvt".into(),
        material_type: engine_render_core::RvtMaterialType::SurfaceAndHeight,
        config: engine_render_core::RvtConfig {
            world_origin_xz: [-256.0, -256.0],
            world_size_m: 512.0,
            virtual_resolution: 8192,
            physical_tiles_per_row: 16,
            max_bakes_per_frame: 8,
        },
        height_bounds_y: [-25.0, 140.0],
        surface_blend_height_m: 0.45,
    });
    for ride in &doc.rides {
        for pair in ride.points.windows(2) {
            let a = yup(pair[0]);
            let b = yup(pair[1]);
            let dx = b.x - a.x;
            let dz = b.z - a.z;
            let len = (dx * dx + dz * dz).sqrt();
            if len > 0.5 {
                let steps = ((len / 3.5).ceil() as usize).clamp(1, 16);
                for s in 0..steps {
                    let t = (s as f32 + 0.5) / steps as f32;
                    let cx = a.x + dx * t;
                    let cz = a.z + dz * t;
                    rvt_world.add_static_stamp(
                        rvt_vol,
                        engine_render_core::GpuRvtStamp::track_groove(
                            rvt_vol,
                            [cx, cz],
                            [dx / len, dz / len],
                            2.2,
                            1.15,
                            0.06,
                            [0.48, 0.40, 0.32],
                            0.90,
                        ),
                    );
                }
            }
        }
    }
    builder.world().insert_resource(rvt_world);

    sky::install(builder)
}
