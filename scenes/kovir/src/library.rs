//! Import Blender Kovir prototype libraries once. Supports 4-layer triplanar terrain,
//! altitude snow top-coat, 12-bone wind foliage with SGGX voxel cuts, fjord water, and rigs.
use anyhow::{Context, Result, ensure};
use engine_assets::{
    AssetRegistry, MaterialFlags, MeshAsset, MeshFlags, ShadingModel, SkeletonAsset, TextureAsset,
    gltf_loader::load_image_texture, load_gltf_scene, skin_foliage_mesh_in_bounds,
};
use engine_core::{AssetHandle, AssetId, EntityTags as T};
use glam::Mat4;
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    horizon: bool,
    wind: bool,
    indexed: bool,
    cast: bool,
    #[serde(default)]
    voxel_surfaces: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerrainLayers {
    coat: String,
    strata: String,
    ground: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surface {
    surface: Option<String>,
    radiance: Option<[f32; 3]>,
    water: Option<[f32; 4]>,
    water_foam: Option<[f32; 4]>,
    terrain: Option<TerrainLayers>,
    top_coat: Option<f32>,
    optics: Option<engine_assets::OpticalLayers>,
    graph: Option<engine_assets::MaterialGraph>,
    parameter: Option<[f32; 4]>,
}

pub struct Part {
    pub mesh: AssetId,
    pub material: AssetId,
    pub tags: T,
    pub triangles: usize,
}

pub struct Model {
    pub horizon: bool,
    pub rig: Option<AssetHandle<SkeletonAsset>>,
    pub parts: Vec<Part>,
}

pub type Library = BTreeMap<String, Model>;

struct Maps {
    albedo: AssetHandle<TextureAsset>,
    normal: AssetHandle<TextureAsset>,
    orm: AssetHandle<TextureAsset>,
}

fn load_maps(root: &Path, assets: &AssetRegistry, name: &str) -> Result<Maps> {
    let read = |suffix: &str, srgb| {
        let key = format!("{name}_{suffix}");
        load_image_texture(
            assets,
            &format!("kovir/{key}"),
            &root.join("maps").join(format!("{key}.png")),
            srgb,
        )
    };
    Ok(Maps {
        albedo: read("color", true)?,
        normal: read("normal", false)?,
        orm: read("orm", false)?,
    })
}

fn get_or_load_maps<'a>(
    root: &Path,
    assets: &AssetRegistry,
    textures: &'a mut BTreeMap<String, Maps>,
    name: &str,
) -> Result<&'a Maps> {
    if !textures.contains_key(name) {
        textures.insert(name.to_owned(), load_maps(root, assets, name)?);
    }
    Ok(&textures[name])
}

pub fn load(
    root: &Path,
    assets: &AssetRegistry,
    sources: &BTreeMap<String, BTreeMap<String, Source>>,
    surfaces: &BTreeMap<String, Surface>,
) -> Result<Library> {
    let mut library = Library::new();
    let mut materials = BTreeMap::new();
    let mut textures = BTreeMap::new();

    for (file, models) in sources {
        let staged = AssetRegistry::new();
        let path = root.join(format!("{file}.glb"));
        let data = load_gltf_scene(&staged, file, &path, ShadingModel::PBR)
            .with_context(|| format!("importing {}", path.display()))?;
        let mut rigs = BTreeMap::new();
        for &handle in &data.skeletons {
            let skeleton = staged.get(handle).context("missing armature")?;
            ensure!(
                skeleton
                    .parents
                    .iter()
                    .enumerate()
                    .all(|(i, p)| p.is_none_or(|parent| (parent as usize) < i)),
                "armature {file} requires parent-first joints"
            );
            let key = format!("kovir/{file}/{}", skeleton.name);
            rigs.insert(handle.id, assets.insert_named(&key, (*skeleton).clone()));
        }
        let mut bounds = BTreeMap::new();
        for inst in &data.instances {
            let source = models
                .get(&inst.name)
                .with_context(|| format!("unknown model {}", inst.name))?;
            ensure!(
                inst.transform.abs_diff_eq(Mat4::IDENTITY, 1.0e-4),
                "unapplied transform on {}",
                inst.name
            );
            if source.wind {
                let b =
                    bounds
                        .entry(&inst.name)
                        .or_insert((f32::INFINITY, f32::NEG_INFINITY, 0f32));
                let mesh = staged.get(inst.mesh).context("missing foliage mesh")?;
                for &[x, y, z] in &mesh.positions {
                    b.0 = b.0.min(y);
                    b.1 = b.1.max(y);
                    b.2 = b.2.max(x * x + z * z);
                }
            }
        }
        for inst in &data.instances {
            let source = &models[&inst.name];
            let rig = inst.skeleton.map(|s| rigs[&s.id]);
            let model = library.entry(inst.name.clone()).or_insert_with(|| Model {
                horizon: source.horizon,
                rig,
                parts: Vec::new(),
            });
            ensure!(
                model.rig.map(|s| s.id) == rig.map(|s| s.id) && !(source.wind && rig.is_some()),
                "conflicting rigs on {}",
                inst.name
            );
            let mat = staged.get(inst.material).context("missing material")?;
            let surface = surfaces.get(&mat.name);
            let emitter = mat.shading == ShadingModel::EMITTER
                || surface.is_some_and(|m| m.radiance.is_some());
            let water = surface.is_some_and(|m| m.water.is_some());
            let key = (mat.name.clone(), source.wind);
            let material = if let Some(id) = materials.get(&key) {
                *id
            } else {
                let mut mat = (*mat).clone();
                if let Some(info) = surface {
                    if let Some(layers) = info.optics {
                        layers
                            .validate()
                            .with_context(|| format!("surface {}", mat.name))?;
                        mat.layers = layers;
                    }
                    if let Some(graph) = &info.graph {
                        mat.program = Some(
                            graph
                                .compile()
                                .with_context(|| format!("surface {}", mat.name))?,
                        );
                    }
                    if let Some(parameter) = info.parameter {
                        mat.parameter = parameter;
                    }
                    if let Some(wave) = info.water {
                        mat.water_wave_params = wave;
                        if let Some([r, g, b, s]) = info.water_foam {
                            mat.water_foam_color = [r, g, b];
                            mat.water_foam_strength = s;
                        } else {
                            mat.water_foam_strength = 0.18;
                        }
                        mat.shading = ShadingModel::WATER;
                    }
                    if let Some(color) = info.radiance {
                        mat.emissive = color;
                        mat.shading = ShadingModel::EMITTER;
                    }
                    if let Some(name) = &info.surface {
                        let maps = get_or_load_maps(root, assets, &mut textures, name)?;
                        mat.albedo_tex = Some(maps.albedo);
                        mat.normal_tex = Some(maps.normal);
                        mat.orm_tex = Some(maps.orm);
                    }
                    if let Some(terrain) = &info.terrain {
                        let coat = get_or_load_maps(root, assets, &mut textures, &terrain.coat)?;
                        let coat_albedo = coat.albedo;
                        let strata =
                            get_or_load_maps(root, assets, &mut textures, &terrain.strata)?;
                        let strata_albedo = strata.albedo;
                        let ground =
                            get_or_load_maps(root, assets, &mut textures, &terrain.ground)?;
                        let ground_albedo = ground.albedo;
                        mat.detail_tex_a = Some(coat_albedo);
                        mat.detail_tex_b = Some(strata_albedo);
                        mat.detail_tex_c = Some(ground_albedo);
                        mat.shading = ShadingModel::TERRAIN;
                        mat.flags |= MaterialFlags::TRIPLANAR_LAYERS
                            | MaterialFlags::RVT_WRITER
                            | MaterialFlags::RVT_SAMPLE_SURFACE
                            | MaterialFlags::RVT_SAMPLE_HEIGHT;
                        mat.coat_strength = 1.0;
                    }
                    if let Some(coat_strength) = info.top_coat {
                        mat.flags |= MaterialFlags::TOP_COAT;
                        mat.coat_strength = coat_strength;
                    }
                }
                if source.wind && mat.flags.contains(MaterialFlags::DOUBLE_SIDED) {
                    mat.shading = ShadingModel::FOLIAGE;
                }
                let id = assets
                    .insert_named(&format!("kovir/surface/{}/{}", key.0, key.1), mat)
                    .id;
                materials.insert(key, id);
                id
            };
            let mut mesh: MeshAsset = (*staged.get(inst.mesh).context("missing geometry")?).clone();
            mesh.name = format!("kovir/{}/{}", inst.name, mat.name);
            let triangles = mesh.indices.len() / 3;
            let mut tags = T::VISIBLE | T::SPATIALLY_LOADED;
            if source.cast && !emitter {
                tags |= T::CAST_SHADOW;
            }
            if source.wind {
                let (min, max, r2) = bounds[&inst.name];
                skin_foliage_mesh_in_bounds(&mut mesh, min, max, r2.sqrt());
                tags |= T::WIND_ANIMATED | T::VOXEL_FOLIAGE;
            }
            if source.wind || source.voxel_surfaces.contains(&mat.name) {
                mesh.flags |= MeshFlags::ALLOW_VOXEL_FALLBACK;
            }
            if rig.is_some() {
                ensure!(
                    mesh.joints.len() == mesh.positions.len()
                        && mesh.weights.len() == mesh.positions.len(),
                    "missing skin on {}",
                    mesh.name
                );
                tags |= T::HAS_SKELETON;
            }
            if source.indexed || triangles < 256 || (emitter && triangles <= 8192 && rig.is_none())
            {
                tags |= T::TRADITIONAL_MESH;
                mesh.flags = MeshFlags::default();
            } else {
                tags |= T::CLUSTER_LOD;
            }
            if water {
                mesh.flags |= MeshFlags::WATER;
            }
            let authored = assets
                .get(AssetHandle::<engine_assets::MaterialAsset>::new(material))
                .context("missing resolved surface")?;
            mesh.bind_bake_surface(&authored, assets);
            let name = mesh.name.clone();
            let id = assets.insert_named(&name, mesh).id;
            model.parts.push(Part {
                mesh: id,
                material,
                tags,
                triangles,
            });
        }
        ensure!(
            models.keys().all(|key| library.contains_key(key)),
            "missing models in {file}"
        );
    }
    Ok(library)
}
