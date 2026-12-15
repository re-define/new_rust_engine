//! Shared static visuals keep the same entity, geometry and wind phase across residency changes.
use super::*;
use engine_assets::{
    MeshAsset, PhysicsProxyAsset, ShadingModel, load_clod_v2, primitives,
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
        let bp = self.at(row.world_position);
        if far {
            debug_assert!(row.can_share_visual());
            bp.shared_entities.push(row);
        } else {
            bp.detail_entities.push(row);
        }
    }

    pub fn publish(self, world: &mut World) {
        for bp in self.data.into_values() {
            world.register_chunk_blueprint(bp);
        }
    }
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
            bp.shared_entities
                .push(row(mesh, material, tags | T::WIND_ANIMATED));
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
            assert!(bp.detail_entities.is_empty() && bp.proxy_entities.is_empty());
            assert_eq!(bp.shared_entities.len(), 2);
            for (i, row) in bp.shared_entities.iter().enumerate() {
                assert!(
                    row.tags
                        .contains(T::CAST_SHADOW | T::CLUSTER_LOD | T::WIND_ANIMATED)
                );
                assert!(row.can_share_visual());
                let mesh = reg.get(AssetHandle::<MeshAsset>::new(row.mesh)).unwrap();
                assert!(engine_assets::is_voxel_dag_mesh(&mesh));
                let mat = reg
                    .get(AssetHandle::<MaterialAsset>::new(row.material))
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
