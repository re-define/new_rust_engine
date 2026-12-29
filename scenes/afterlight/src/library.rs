//! Import Blender's prototype libraries once. Every placement shares the same
//! mesh, wind data, material and set of virtual textures.
use anyhow::{Context, Result, ensure};
use engine_sim::authoring::{
    AssetHandle, AssetId, AssetRegistry, EntityTags as T, MaterialAsset, MaterialFlags,
    MaterialGraph, MeshAsset, MeshFlags, OpticalLayers, ShadingModel, SkeletonAsset, TextureAsset,
    bake_coverage_pair, load_gltf_scene, load_image_texture, skin_foliage_mesh_in_bounds,
};
use glam::Mat4;
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    horizon: bool,
    wind: bool,
    cast: bool,
    /// Layered static details may use voxel cuts independently of wind skinning.
    #[serde(default)]
    voxel_surfaces: Vec<String>,
    #[serde(default)]
    coverage: Option<CoverageLayers>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CoverageLayers {
    detail: String,
    backing: String,
    pitch: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Surface {
    surface: Option<String>,
    radiance: Option<[f32; 3]>,
    water: Option<[f32; 4]>,
    optics: Option<OpticalLayers>,
    graph: Option<MaterialGraph>,
    parameter: Option<[f32; 4]>,
}

pub(crate) struct Part {
    pub mesh: AssetId,
    pub material: AssetId,
    pub tags: T,
    pub triangles: usize,
    /// True when this primitive uses the tintable body paint surface (`"Postal"`), allowing
    /// per-vehicle fleet liveries and per-pedestrian outfit colors without tinting glass/lights.
    pub paintable: bool,
}

pub(crate) struct Model {
    pub horizon: bool,
    pub rig: Option<AssetHandle<SkeletonAsset>>,
    pub parts: Vec<Part>,
}

pub(crate) type Library = BTreeMap<String, Model>;

fn filter_pair(
    assets: &AssetRegistry,
    name: &str,
    model: &mut Model,
    layers: &CoverageLayers,
    materials: &BTreeMap<(String, bool), AssetId>,
) -> Result<()> {
    let lookup = |surface: &str| -> Result<_> {
        let id = materials
            .get(&(surface.to_owned(), false))
            .context("unknown coverage surface")?;
        let mut parts = model
            .parts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.material == *id);
        let (index, part) = parts.next().context("missing coverage primitive")?;
        ensure!(parts.next().is_none(), "ambiguous coverage primitive");
        let mesh = assets
            .get(AssetHandle::<MeshAsset>::new(part.mesh))
            .context("missing coverage mesh")?;
        Ok((index, mesh))
    };
    let (i, detail) = lookup(&layers.detail)?;
    let (j, backing) = lookup(&layers.backing)?;
    let variants = bake_coverage_pair(&detail, &backing, layers.pitch)?;
    for (index, mut mat) in [i, j].into_iter().zip(variants) {
        let key = format!("afterlight/coverage/{name}/{}", mat.name);
        mat.name = key.clone();
        model.parts[index].material = assets.insert_named(&key, mat).id;
    }
    Ok(())
}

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
            &format!("afterlight/{key}"),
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

#[derive(Default)]
struct ImportCache {
    materials: BTreeMap<(String, bool), AssetId>,
    textures: BTreeMap<String, Maps>,
}

impl ImportCache {
    fn resolve_material(
        &mut self,
        root: &Path,
        assets: &AssetRegistry,
        base: &MaterialAsset,
        surface: Option<&Surface>,
        wind: bool,
    ) -> Result<AssetId> {
        let key = (base.name.clone(), wind);
        if let Some(&id) = self.materials.get(&key) {
            return Ok(id);
        }
        let mut mat = base.clone();
        if let Some(info) = surface {
            if let Some(layers) = info.optics {
                layers
                    .validate()
                    .with_context(|| format!("surface {}", mat.name))?;
                mat.layers = layers;
                if layers.transmission > 0. {
                    mat.metallic = 0.;
                }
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
                mat.water_foam_strength = 0.04;
                mat.shading = ShadingModel::WATER;
            }
            if let Some(color) = info.radiance {
                mat.emissive = color;
                mat.shading = ShadingModel::EMITTER;
            }
            if let Some(name) = &info.surface {
                if !self.textures.contains_key(name) {
                    self.textures
                        .insert(name.clone(), load_maps(root, assets, name)?);
                }
                let maps = &self.textures[name];
                mat.albedo_tex = Some(maps.albedo);
                mat.normal_tex = Some(maps.normal);
                mat.orm_tex = Some(maps.orm);
            }
        }
        if wind && mat.flags.contains(MaterialFlags::DOUBLE_SIDED) {
            mat.shading = ShadingModel::FOLIAGE;
        }
        let id = assets
            .insert_named(&format!("afterlight/surface/{}/{}", key.0, key.1), mat)
            .id;
        self.materials.insert(key, id);
        Ok(id)
    }
}

fn load_rigs(
    staged: &AssetRegistry,
    assets: &AssetRegistry,
    file: &str,
    skeletons: &[AssetHandle<SkeletonAsset>],
) -> Result<BTreeMap<AssetId, AssetHandle<SkeletonAsset>>> {
    let mut rigs = BTreeMap::new();
    for &handle in skeletons {
        let skeleton = staged.get(handle).context("missing armature")?;
        ensure!(
            skeleton
                .parents
                .iter()
                .enumerate()
                .all(|(i, p)| p.is_none_or(|parent| (parent as usize) < i)),
            "armature {file} requires parent-first joints"
        );
        let key = format!("afterlight/{file}/{}", skeleton.name);
        rigs.insert(handle.id, assets.insert_named(&key, (*skeleton).clone()));
    }
    Ok(rigs)
}

struct PartSpec<'a> {
    model_name: &'a str,
    mat_name: &'a str,
    material: AssetId,
    source: &'a Source,
    wind_bounds: Option<(f32, f32, f32)>,
    emitter: bool,
    water: bool,
    has_rig: bool,
}

fn build_mesh_part(
    assets: &AssetRegistry,
    mut mesh: MeshAsset,
    spec: PartSpec<'_>,
) -> Result<Part> {
    mesh.name = format!("afterlight/{}/{}", spec.model_name, spec.mat_name);
    let triangles = mesh.indices.len() / 3;
    let mut tags = T::VISIBLE | T::SPATIALLY_LOADED;
    if spec.source.cast && !spec.emitter {
        tags |= T::CAST_SHADOW;
    }
    if let Some((min, max, r2)) = spec.wind_bounds {
        skin_foliage_mesh_in_bounds(&mut mesh, min, max, r2.sqrt());
        tags |= T::WIND_ANIMATED | T::VOXEL_FOLIAGE;
    }
    if spec.source.wind
        || spec
            .source
            .voxel_surfaces
            .iter()
            .any(|s| s == spec.mat_name)
    {
        mesh.flags |= MeshFlags::ALLOW_VOXEL_FALLBACK;
    }
    if spec.has_rig {
        ensure!(
            mesh.joints.len() == mesh.positions.len() && mesh.weights.len() == mesh.positions.len(),
            "missing skin on {}",
            mesh.name
        );
        tags |= T::HAS_SKELETON;
    }
    if spec.water {
        tags |= T::TRADITIONAL_MESH;
        mesh.flags = MeshFlags::WATER;
    } else {
        tags |= T::CLUSTER_LOD;
        mesh.flags |= MeshFlags::DAG_ELIGIBLE;
    }
    let paintable = spec.mat_name == "Postal";
    let authored = assets
        .get(AssetHandle::<MaterialAsset>::new(spec.material))
        .context("missing resolved surface")?;
    mesh.bind_bake_surface(&authored, assets);
    let name = mesh.name.clone();
    let id = assets.insert_named(&name, mesh).id;
    Ok(Part {
        mesh: id,
        material: spec.material,
        tags,
        triangles,
        paintable,
    })
}

pub(crate) fn load(
    root: &Path,
    assets: &AssetRegistry,
    sources: &BTreeMap<String, BTreeMap<String, Source>>,
    surfaces: &BTreeMap<String, Surface>,
) -> Result<Library> {
    let mut library = Library::new();
    let mut cache = ImportCache::default();
    for (name, surface) in surfaces {
        ensure!(
            surface.radiance.is_none() || surface.water.is_none(),
            "ambiguous shading model for {name}"
        );
    }
    for (file, models) in sources {
        let staged = AssetRegistry::new();
        let path = root.join(format!("{file}.glb"));
        let data = load_gltf_scene(&staged, file, &path, ShadingModel::PBR)
            .with_context(|| format!("importing {}", path.display()))?;
        let rigs = load_rigs(&staged, assets, file, &data.skeletons)?;
        let mut bounds = BTreeMap::new();
        for inst in &data.instances {
            let source = models
                .get(&inst.name)
                .with_context(|| format!("unknown model {}", inst.name))?;
            ensure!(
                inst.transform.abs_diff_eq(Mat4::IDENTITY, 1.0e-5),
                "unapplied transform on {}",
                inst.name
            );
            if source.wind {
                // One trunk/canopy coordinate system across all material primitives.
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
            let material = cache.resolve_material(root, assets, &mat, surface, source.wind)?;
            let mesh: MeshAsset = (*staged.get(inst.mesh).context("missing geometry")?).clone();
            let part = build_mesh_part(
                assets,
                mesh,
                PartSpec {
                    model_name: &inst.name,
                    mat_name: &mat.name,
                    material,
                    source,
                    wind_bounds: source.wind.then(|| bounds[&inst.name]),
                    emitter,
                    water,
                    has_rig: rig.is_some(),
                },
            )?;
            model.parts.push(part);
        }
        ensure!(
            models.keys().all(|key| library.contains_key(key)),
            "missing models in {file}"
        );
    }
    for (name, source) in sources.values().flat_map(|models| models.iter()) {
        if let Some(pair) = &source.coverage {
            ensure!(!source.wind, "rigid coverage required on {name}");
            let model = library.get_mut(name).context("missing coverage model")?;
            filter_pair(assets, name, model, pair, &cache.materials)
                .with_context(|| format!("coverage of {name}"))?;
        }
    }
    Ok(library)
}
