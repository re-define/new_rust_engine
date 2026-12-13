//! Both streaming layers use the same mesh DAGs. Switching a partition
//! changes ownership, never the shape, shading or wind phase of a tree.
use super::*;
use engine_assets::{
    MeshAsset, MeshFlags, PhysicsProxyAsset, ShadingModel, load_clod_v2, primitives,
    skin_foliage_mesh_in_bounds,
};
use engine_world::{ChunkBlueprint, streaming::chunk_coord};
use std::collections::BTreeMap;

pub fn tiled(reg: &AssetRegistry, label: &str, uv: [f32; 2]) -> AssetId {
    let mut m = primitives::unit_cube();
    for p in &mut m.uvs {
        p[0] *= uv[0];
        p[1] *= uv[1];
    }
    reg.insert_named(label, m).id
}
pub fn solid(reg: &AssetRegistry, label: &str, size: Vec3) -> AssetId {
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
pub fn bounds(m: &MeshAsset) -> (Vec3, Vec3) {
    m.positions.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), &v| {
            let p = Vec3::from_array(v);
            (lo.min(p), hi.max(p))
        },
    )
}

pub struct Cells {
    size: f32,
    data: BTreeMap<(i32, i32), ChunkBlueprint>,
}

impl Cells {
    pub fn new(size: f32) -> Self {
        Self {
            size,
            data: BTreeMap::new(),
        }
    }

    fn at(&mut self, p: DVec3) -> &mut ChunkBlueprint {
        let coord = chunk_coord(p, self.size);
        self.data
            .entry((coord.z, coord.x))
            .or_insert_with(|| ChunkBlueprint {
                coord,
                ..Default::default()
            })
    }

    /// Retain the same mesh at distance for cheap surfaces and native cluster LODs.
    pub fn add(&mut self, row: EntitySpawnDesc, far: bool) {
        let mesh = row.mesh;
        self.add_with_proxy(row, far.then_some(mesh));
    }

    pub fn add_with_proxy(&mut self, row: EntitySpawnDesc, proxy: Option<AssetId>) {
        let bp = self.at(row.world_position);
        if let Some(mesh) = proxy {
            bp.proxy_entities.push(EntitySpawnDesc {
                tags: proxy_tags(row.tags),
                mesh,
                material: row.material,
                rotation: row.rotation,
                scale: row.scale,
                world_position: row.world_position,
                ..Default::default()
            });
        }
        bp.detail_entities.push(row);
    }

    pub fn publish(self, world: &mut World) {
        for bp in self.data.into_values() {
            world.register_chunk_blueprint(bp);
        }
    }
}

fn proxy_tags(source: T) -> T {
    let mut tags = T::VISIBLE | T::HLOD_PROXY | T::SPATIALLY_LOADED;
    if source.contains(T::CAST_SHADOW) {
        tags.insert(T::CAST_SHADOW);
    }
    tags
}

pub struct Tree {
    parts: [(AssetId, AssetId); 2],
    base: f32,
    height: f32,
}

impl Tree {
    pub fn load(
        reg: &AssetRegistry,
        assets: &Path,
        species: &str,
        color: [f32; 4],
    ) -> Result<Self> {
        let load = |part: &str| -> Result<MeshAsset> {
            Ok(load_clod_v2(&assets.join(format!("citadel/{species}_{part}.clod")))?.mesh)
        };
        let mut wood = load("wood")?;
        let mut leaves = load("canopy")?;
        let (a, b) = bounds(&wood);
        let (c, d) = bounds(&leaves);
        let lo = a.min(c);
        let hi = b.max(d);
        let radius = lo.abs().max(hi.abs());
        for mesh in [&mut wood, &mut leaves] {
            skin_foliage_mesh_in_bounds(mesh, lo.y, hi.y, radius.x.hypot(radius.z));
        }
        let wood_mat = paint(
            reg,
            &format!("{species}/bark"),
            [0.16, 0.072, 0.037, 1.],
            0.,
        );
        let leaf_mat = foliage(reg, &format!("{species}/leaves"), color);
        Ok(Self {
            parts: [
                (
                    reg.insert_named(&format!("{species}/trunk"), wood).id,
                    wood_mat,
                ),
                (
                    reg.insert_named(&format!("{species}/crown"), leaves).id,
                    leaf_mat,
                ),
            ],
            base: lo.y,
            height: hi.y - lo.y,
        })
    }

    pub fn plant(&self, cells: &mut Cells, foot: Vec3, height: f32, rotation: Quat) {
        let scale = height / self.height;
        let world_position = (foot - Vec3::Y * (self.base * scale)).as_dvec3();
        let bp = cells.at(world_position);
        let row = |mesh, material, tags| EntitySpawnDesc {
            world_position,
            rotation,
            scale: Vec3::splat(scale),
            tags,
            mesh,
            material,
            ..Default::default()
        };
        let tags = T::VISIBLE | T::SPATIALLY_LOADED | T::CAST_SHADOW | T::CLUSTER_LOD;
        for (mesh, material) in self.parts {
            bp.detail_entities
                .push(row(mesh, material, tags | T::WIND_ANIMATED));
            // Both tags select the same position-keyed shared wind palette.
            bp.proxy_entities
                .push(row(mesh, material, tags | T::HLOD_PROXY | T::VOXEL_FOLIAGE));
        }
    }
}

pub fn foliage(reg: &AssetRegistry, name: &str, base_color: [f32; 4]) -> AssetId {
    reg.insert_named(
        name,
        MaterialAsset {
            name: name.into(),
            shading: ShadingModel::Foliage,
            base_color,
            roughness: 0.72,
            ..Default::default()
        },
    )
    .id
}

/// Shared opaque rock proxy. One vertex per occupied bin, preserving face
/// winding and dropping collapsed/repeated triangles. No skin or DAG work.
pub fn rock_shell(src: &MeshAsset) -> MeshAsset {
    use std::collections::{HashMap, HashSet};
    let (lo, hi) = bounds(src);
    let mut cells = HashMap::new();
    let mut points = Vec::new();
    let remap: Vec<_> = src
        .positions
        .iter()
        .zip(&src.normals)
        .map(|(&p, &n)| {
            let p = Vec3::from(p);
            let key = ((p - lo) * 12. / (hi - lo).max(Vec3::splat(1e-6))).as_ivec3();
            let id = *cells.entry(key).or_insert_with(|| {
                let id = points.len();
                points.push((Vec3::ZERO, Vec3::ZERO, 0.));
                id
            });
            let v = &mut points[id];
            v.0 += p;
            v.1 += Vec3::from(n);
            v.2 += 1.;
            id as u32
        })
        .collect();
    let mut seen = HashSet::new();
    let mut indices = Vec::new();
    for face in src.indices.chunks_exact(3) {
        let tri = [0, 1, 2].map(|i| remap[face[i] as usize]);
        let mut key = tri;
        key.sort_unstable();
        if key[0] != key[1] && key[1] != key[2] && seen.insert(key) {
            indices.extend(tri);
        }
    }
    // Sample UVs at a real source vertex near the centroid. Averaging all
    // UVs in the bucket would mix distant islands at chart boundaries.
    let mut uvs = vec![[0.; 2]; points.len()];
    let mut nearest = vec![f32::INFINITY; points.len()];
    for ((&p, &uv), &id) in src.positions.iter().zip(&src.uvs).zip(&remap) {
        let i = id as usize;
        let d = Vec3::from(p).distance_squared(points[i].0 / points[i].2);
        if d < nearest[i] {
            nearest[i] = d;
            uvs[i] = uv;
        }
    }
    let mut mesh = MeshAsset {
        name: format!("{} HLOD", src.name),
        positions: points
            .iter()
            .map(|(p, _, k)| (*p / *k).to_array())
            .collect(),
        normals: points
            .iter()
            .map(|(_, n, _)| n.normalize_or(Vec3::Y).to_array())
            .collect(),
        uvs,
        indices,
        joints: vec![],
        weights: vec![],
        flags: MeshFlags::PROXY_HLOD,
        plant: None,
        bounds_center: [0.; 3],
        bounds_radius: 0.,
    };
    mesh.compute_bounds();
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::AssetHandle;

    #[test]
    fn tree_layers_share_dags_materials_and_wind_without_proxy_physics() -> Result<()> {
        let reg = AssetRegistry::new();
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for species in ["imperial_pine", "sacred_banyan"] {
            let tree = Tree::load(&reg, &assets, species, [0.12, 0.4, 0.15, 1.])?;
            let mut cells = Cells::new(32.);
            tree.plant(
                &mut cells,
                Vec3::new(-0.01, 24., 32.),
                15.,
                Quat::from_rotation_y(1.4),
            );
            let bp = &cells.data[&(1, -1)];
            assert_eq!(bp.detail_entities.len(), 2);
            assert_eq!(bp.proxy_entities.len(), 2);
            for (i, (near, far)) in bp
                .detail_entities
                .iter()
                .zip(&bp.proxy_entities)
                .enumerate()
            {
                assert!(
                    far.tags.contains(
                        T::HLOD_PROXY | T::CAST_SHADOW | T::CLUSTER_LOD | T::VOXEL_FOLIAGE
                    )
                );
                assert!(!far.skeleton.is_valid() && !far.physics_proxy.is_valid());
                assert_eq!((near.mesh, near.material), (far.mesh, far.material));
                assert_eq!(near.world_position, far.world_position);
                assert_eq!(near.rotation, far.rotation);
                assert_eq!(near.scale, far.scale);
                assert!(near.tags.contains(T::WIND_ANIMATED | T::CLUSTER_LOD));
                let mesh = reg.get(AssetHandle::<MeshAsset>::new(far.mesh)).unwrap();
                assert!(engine_assets::is_voxel_dag_mesh(&mesh));
                let mat = reg
                    .get(AssetHandle::<MaterialAsset>::new(far.material))
                    .unwrap();
                assert_eq!(
                    mat.shading,
                    if i == 0 {
                        ShadingModel::Pbr
                    } else {
                        ShadingModel::Foliage
                    }
                );
            }
        }
        Ok(())
    }
}
