//! Build one independent, sparse quadtree per compatible render family.
//! Source order and negative coordinates are deterministic across cooks.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Family {
    pub mesh: AssetId,
    pub material: AssetId,
    pub policy: ClusterGeometryComponent,
    pub tint: u32,
    pub wind: bool,
    pub cast: bool,
    pub far: bool,
    pub horizon: bool,
}

type Tile = (i64, i64);
fn tile(p: DVec3, size: f32) -> Tile {
    (
        (p.x / f64::from(size)).floor() as i64,
        (p.z / f64::from(size)).floor() as i64,
    )
}
fn origin((x, z): Tile, size: f32) -> DVec3 {
    DVec3::new(x as f64 + 0.5, 0., z as f64 + 0.5) * f64::from(size)
}
#[derive(Default)]
pub(super) struct Sources {
    families: BTreeMap<Family, BTreeMap<Tile, Vec<StaticRow>>>,
    meshes: std::collections::HashMap<AssetId, Option<Arc<MeshAsset>>>,
}
fn packable(d: &EntitySpawnDesc) -> bool {
    // Unknown gameplay tags must not be silently discarded by the visual path.
    let allowed = T::SPATIALLY_LOADED
        | T::VISIBLE
        | T::CAST_SHADOW
        | T::CLUSTER_LOD
        | T::TRADITIONAL_MESH
        | T::VOXEL_FOLIAGE
        | T::WIND_ANIMATED;
    d.name.is_empty()
        && d.can_share_visual()
        && !d.physics_proxy.is_valid()
        && d.mesh.is_valid()
        && !d.assembly.is_valid()
        && d.tags.contains(T::VISIBLE | T::SPATIALLY_LOADED)
        && !d.tags.intersects(!allowed)
}
impl Sources {
    pub fn extract(
        &mut self,
        rows: &mut Vec<EntitySpawnDesc>,
        horizon: bool,
        cfg: RepresentationConfig,
        assets: &AssetRegistry,
    ) -> Result<()> {
        // Keep only the ECS rows in the blueprint. Draining into a new small
        // vector also releases the capacity of cells packed almost entirely
        // into render blocks. The source registry is read once per mesh.
        for d in std::mem::take(rows) {
            if !packable(&d) {
                rows.push(d);
                continue;
            }
            let Some(mesh) = self
                .meshes
                .entry(d.mesh)
                .or_insert_with(|| assets.get(AssetHandle::<MeshAsset>::new(d.mesh)))
            else {
                rows.push(d);
                continue;
            };
            let tile = tile(d.world_position, cfg.leaf_m);
            let pos = (d.world_position - origin(tile, cfg.leaf_m)).as_vec3();
            ensure!(
                pos.is_finite()
                    && d.rotation.is_finite()
                    && d.rotation.is_normalized()
                    && d.scale.is_finite()
                    && d.bounds_radius.is_finite(),
                "invalid static transform for {}",
                mesh.name
            );
            let model = Mat4::from_scale_rotation_translation(d.scale, d.rotation, pos);
            let wind = d.tags.intersects(T::WIND_ANIMATED | T::VOXEL_FOLIAGE);
            let offset = if wind && !mesh.joints.is_empty() {
                (foliage_wind_variant(d.world_position) * FOLIAGE_BONE_COUNT) as u32
            } else {
                u32::MAX
            };
            let row = StaticRow::from_model(model, mesh, d.bounds_radius, offset);
            let cast = d.tags.contains(T::CAST_SHADOW);
            let key = Family {
                mesh: d.mesh,
                material: d.material,
                policy: ClusterGeometryComponent::from_tags(d.tags),
                tint: pack_unorm8x4(d.tint),
                wind,
                cast,
                far: cast && row.bounds[3] >= FAR_SHADOW_MIN_RADIUS_M,
                horizon,
            };
            self.families
                .entry(key)
                .or_default()
                .entry(tile)
                .or_default()
                .push(row);
        }
        Ok(())
    }
    pub fn retain_pages(&mut self, scene: &StaticScene, assets: &AssetRegistry) -> Result<()> {
        for p in scene.pages.iter().filter(|p| !p.is_aggregate()) {
            let mesh = self
                .meshes
                .entry(p.mesh)
                .or_insert_with(|| assets.get(AssetHandle::<MeshAsset>::new(p.mesh)))
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("static mesh {:?} unavailable", p.mesh))?;
            for row in &p.rows {
                let model = row.model_at(DVec3::ZERO);
                let wind_offset = if p.wind && !mesh.joints.is_empty() {
                    (foliage_wind_variant(p.origin + model.w_axis.truncate().as_dvec3())
                        * FOLIAGE_BONE_COUNT) as u32
                } else {
                    u32::MAX
                };
                let row = StaticRow::from_model(model, mesh, row.radius_floor, wind_offset);
                let key = Family {
                    mesh: p.mesh,
                    material: p.material,
                    policy: p.policy,
                    tint: p.tint,
                    wind: p.wind,
                    cast: p.cast_shadow,
                    far: p.cast_shadow && row.bounds[3] >= FAR_SHADOW_MIN_RADIUS_M,
                    horizon: p.horizon,
                };
                self.families
                    .entry(key)
                    .or_default()
                    .entry(tile(p.origin, scene.leaf_m))
                    .or_default()
                    .push(row);
            }
        }
        Ok(())
    }
    pub fn publish(
        self,
        world: &mut World,
        cfg: RepresentationConfig,
        assets: &AssetRegistry,
    ) -> Result<()> {
        let mut out = Catalog::default();
        let mut dependencies = HashSet::new();
        let mut templates = aggregate::Templates::default();
        let mut disabled = ReductionCache::default();
        let cache = world
            .resource_mut::<ReductionCache>()
            .unwrap_or(&mut disabled);
        for (family, tiles) in self.families {
            dependencies.extend([family.mesh, family.material]);
            let template = templates.get(family, assets, cache)?;
            let mut layer = BTreeMap::new();
            for (coord, rows) in tiles {
                let pos = origin(coord, cfg.leaf_m);
                let (page, min, max) =
                    out.add_page(family, pos, rows, Vec::new(), HlodLayerType::Instancing);
                let node = RepresentationNode {
                    level: 0,
                    min,
                    max,
                    horizon: family.horizon,
                    error_m: 0.,
                    original: page..page + 1,
                    aggregate: 0..0,
                    children: Vec::new(),
                };
                let branch = out.add_node(node, vec![page], family, template, assets);
                layer.insert(coord, branch);
            }
            for level in 1..cfg.levels {
                if layer.len() < 2 {
                    break;
                }
                let mut parents = BTreeMap::<Tile, Vec<Branch>>::new();
                for ((x, z), branch) in layer {
                    parents
                        .entry((x.div_euclid(2), z.div_euclid(2)))
                        .or_default()
                        .push(branch);
                }
                layer = BTreeMap::new();
                for (coord, mut children) in parents {
                    if children.len() == 1 {
                        layer.insert(coord, children.pop().unwrap());
                        continue;
                    }
                    let mut node = RepresentationNode {
                        level,
                        min: DVec3::INFINITY,
                        max: DVec3::NEG_INFINITY,
                        horizon: family.horizon,
                        error_m: 0.,
                        original: 0..0,
                        aggregate: 0..0,
                        children: Vec::with_capacity(children.len()),
                    };
                    let mut sources = Vec::new();
                    for child in children {
                        let n = &out.nodes[child.index as usize];
                        node.min = node.min.min(n.min);
                        node.max = node.max.max(n.max);
                        node.children.push(child.index);
                        sources.extend(child.sources);
                    }
                    layer.insert(coord, out.add_node(node, sources, family, template, assets));
                }
            }
        }
        let index = RepresentationIndex::new(cfg, out.nodes, out.pages.len().try_into()?)?;
        world.install_representations(index);
        world.insert_resource(StaticScene {
            has_wind: out.pages.iter().any(|p| p.wind),
            pages: out.pages.into(),
            dependencies,
            mesh_cursor: assets.cursor_now_of::<MeshAsset>(),
            material_cursor: assets.cursor_now_of::<MaterialAsset>(),
            leaf_m: cfg.leaf_m,
            archive: None,
        });
        Ok(())
    }
}
struct Branch {
    index: u32,
    sources: Vec<u32>,
}
#[derive(Default)]
struct Catalog {
    pages: Vec<Arc<StaticPage>>,
    nodes: Vec<RepresentationNode>,
    merged: aggregate::Merged,
}
impl Catalog {
    fn add_page(
        &mut self,
        f: Family,
        origin: DVec3,
        rows: Vec<StaticRow>,
        sources: Vec<u32>,
        layer_type: HlodLayerType,
    ) -> (u32, DVec3, DVec3) {
        // Keep the union of the individual bounds for partition and error
        // tests. Boxing the enclosing sphere again inflates long thin pages.
        let mut lo = DVec3::INFINITY;
        let mut hi = DVec3::NEG_INFINITY;
        let mut scale = 0_f32;
        for row in &rows {
            lo = lo.min(row.center().as_dvec3() - f64::from(row.bounds[3]));
            hi = hi.max(row.center().as_dvec3() + f64::from(row.bounds[3]));
            scale = scale.max(max_scale(row.model_at(DVec3::ZERO)));
        }
        let center = ((lo + hi) * 0.5).as_vec3();
        let radius = rows
            .iter()
            .map(|r| r.center().distance(center) + r.bounds[3])
            .fold(0_f32, f32::max);
        let id = self.pages.len() as u32;
        let count = rows.len() as u32;
        self.pages.push(Arc::new(StaticPage {
            id,
            origin,
            mesh: f.mesh,
            material: f.material,
            tint: f.tint,
            policy: f.policy,
            wind: f.wind,
            cast_shadow: f.cast,
            far_shadow: f.far,
            horizon: f.horizon,
            rows: rows.into_boxed_slice(),
            original_rows: if sources.is_empty() {
                count
            } else {
                sources
                    .iter()
                    .map(|&i| self.pages[i as usize].rows.len() as u32)
                    .sum()
            },
            sources: sources.into_boxed_slice(),
            center: origin + center.as_dvec3(),
            radius,
            max_scale: scale,
            layer_type,
        }));
        (id, origin + lo, origin + hi)
    }
    fn add_node(
        &mut self,
        mut node: RepresentationNode,
        sources: Vec<u32>,
        family: Family,
        template: Option<&aggregate::Template>,
        assets: &AssetRegistry,
    ) -> Branch {
        let index = self.nodes.len() as u32;
        if let Some(template) = template
            && let Some(proxy) =
                template.build(&self.pages, &sources, &node, assets, &mut self.merged)
        {
            let f = Family {
                mesh: proxy.mesh,
                policy: ClusterGeometryComponent {
                    mode: GeometryMode::Traditional,
                    allow_voxel_fallback: false,
                },
                ..family
            };
            let (id, _, _) = self.add_page(
                f,
                proxy.origin,
                proxy.rows,
                sources.clone(),
                proxy.layer_type,
            );
            node.aggregate = id..id + 1;
            node.error_m = proxy.error;
        }
        self.nodes.push(node);
        Branch { index, sources }
    }
}
