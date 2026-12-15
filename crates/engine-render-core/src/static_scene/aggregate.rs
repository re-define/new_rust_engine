//! Build real indexed HLOD meshes. A compatible instanced proxy can reuse one
//! simplified source when a merged mesh would cost more than the draw it saves.
use super::{build::Family, *};
use engine_assets::{MaterialFlags, ShadingModel, dag_bvh::simplify_static_triangles};
use std::collections::HashMap;

const MAX_MERGED_TRIANGLES: usize = 1 << crate::layout::VIS_DIRECT_PRIM_BITS;
const MAX_MERGED_ASSETS: usize = crate::GpuSceneCache::MAX_MESHES / 8;

#[derive(Default)]
pub(super) struct Templates(HashMap<(AssetId, bool), Option<Template>>);
pub(super) struct Template {
    mesh: Arc<MeshAsset>,
    reduced: Option<AssetId>,
    error: f32,
}
pub(super) struct Proxy {
    pub mesh: AssetId,
    pub origin: DVec3,
    pub rows: Vec<StaticRow>,
    pub error: f32,
}

impl Templates {
    pub fn get(&mut self, f: Family, assets: &AssetRegistry) -> Result<Option<&Template>> {
        if f.wind {
            return Ok(None);
        }
        let material = assets.get(AssetHandle::<MaterialAsset>::new(f.material));
        if f.material.is_valid() && material.is_none()
            || material.as_ref().is_some_and(|m| {
                m.alpha_cutoff > 0.
                    || matches!(
                        m.shading,
                        ShadingModel::Foliage | ShadingModel::Water | ShadingModel::Emitter
                    )
            })
        {
            return Ok(None);
        }
        let world_uv = material.as_ref().is_some_and(|m| {
            m.flags.contains(MaterialFlags::TRIPLANAR_LAYERS)
                && !m.flags.contains(MaterialFlags::VERTEX_PALETTE)
                && !m.flags.contains(MaterialFlags::UV_LUT)
        });
        let entry = self.0.entry((f.mesh, world_uv));
        if let std::collections::hash_map::Entry::Occupied(e) = entry {
            return Ok(e.into_mut().as_ref());
        }
        let mesh = assets
            .get(AssetHandle::<MeshAsset>::new(f.mesh))
            .ok_or_else(|| anyhow::anyhow!("missing source mesh {:?}", f.mesh))?;
        ensure!(
            mesh.indices.len().is_multiple_of(3)
                && mesh
                    .indices
                    .iter()
                    .all(|&i| (i as usize) < mesh.positions.len()),
            "invalid mesh indices for {}",
            mesh.name
        );
        let candidate = if !mesh.joints.is_empty()
            || !mesh.weights.is_empty()
            || mesh.plant.is_some()
            || mesh.flags.0
                & (MeshFlags::PROXY_HLOD | MeshFlags::WATER | MeshFlags::TERRAIN_TRADITIONAL).0
                != 0
            || mesh.indices.is_empty()
        {
            None
        } else if mesh.indices.len() / 3 <= MAX_MERGED_TRIANGLES {
            Some(Template {
                mesh,
                reduced: None,
                error: 0.,
            })
        } else {
            reduce(&mesh, world_uv).map(|(mut reduced, error)| {
                let name = format!("hlod/rigid/{:016x}/{}", f.mesh.0, world_uv);
                reduced.name = name.clone();
                let handle = assets.insert_named(&name, reduced);
                Template {
                    mesh: assets.get(handle).unwrap(),
                    reduced: Some(handle.id),
                    error,
                }
            })
        };
        Ok(entry.or_insert(candidate).as_ref())
    }
}
fn empty(flags: MeshFlags) -> MeshAsset {
    MeshAsset {
        name: String::new(),
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        joints: Vec::new(),
        weights: Vec::new(),
        indices: Vec::new(),
        bounds_center: [0.; 3],
        bounds_radius: 0.,
        plant: None,
        flags: MeshFlags::PROXY_HLOD | MeshFlags(flags.0 & MeshFlags::UV_BAKED_VERTEX_ATTRS.0),
    }
}
fn reduce(source: &MeshAsset, world_uv: bool) -> Option<(MeshAsset, f32)> {
    // UV-driven surfaces keep all seams and their original vertex attributes.
    // World-space triplanar surfaces may weld coincident geometric endpoints.
    let mut triangles = source
        .indices
        .chunks_exact(3)
        .map(|v| [v[0], v[1], v[2]])
        .collect::<Vec<_>>();
    if world_uv && !source.flags.contains(MeshFlags::UV_BAKED_VERTEX_ATTRS) {
        let mut weld = HashMap::new();
        for tri in &mut triangles {
            for i in tri {
                let p =
                    source.positions[*i as usize].map(|x| if x == 0. { 0 } else { x.to_bits() });
                *i = *weld.entry(p).or_insert(*i);
            }
        }
    }
    let (result, error) = simplify_static_triangles(
        &source.positions,
        &triangles,
        1400,
        source.bounds_radius * 0.08,
    );
    if result.len() > MAX_MERGED_TRIANGLES
        || result.len() * 2 > triangles.len()
        || result.is_empty()
    {
        return None;
    }
    let mut reduced = empty(source.flags);
    let mut slots = vec![u32::MAX; source.positions.len()];
    for id in result.into_iter().flatten() {
        let i = id as usize;
        if slots[i] == u32::MAX {
            slots[i] = reduced.positions.len() as u32;
            reduced.positions.push(source.positions[i]);
            reduced
                .normals
                .push(source.normals.get(i).copied().unwrap_or([0., 1., 0.]));
            reduced
                .uvs
                .push(source.uvs.get(i).copied().unwrap_or_default());
        }
        reduced.indices.push(slots[i]);
    }
    reduced.compute_bounds();
    Some((reduced, error))
}
impl Template {
    pub fn build(
        &self,
        pages: &[Arc<StaticPage>],
        sources: &[u32],
        node: &RepresentationNode,
        assets: &AssetRegistry,
        merged: &mut usize,
    ) -> Option<Proxy> {
        let blocks = || sources.iter().map(|&i| &pages[i as usize]);
        let count = blocks().map(|p| p.rows.len()).sum::<usize>();
        let error = blocks()
            .map(|p| self.error * p.max_scale)
            .fold(0_f32, f32::max);
        let triangles = self.mesh.indices.len() / 3;
        // Only spend a distinct mesh slot if we retire enough independent rows.
        // A proxy never requires a wider visibility encoding than its source.
        if count >= 3 && count <= MAX_MERGED_TRIANGLES / triangles && *merged < MAX_MERGED_ASSETS {
            let origin = (node.min + node.max) * 0.5;
            let mut mesh = empty(self.mesh.flags);
            for p in blocks() {
                for row in &p.rows {
                    append(&mut mesh, &self.mesh, row.model_at(p.origin - origin))?;
                }
            }
            let first = blocks().next()?;
            let key = format!(
                "hlod/merged/{:016x}/{:016x}/{}/{}/{}",
                first.mesh.0,
                first.material.0,
                first.id,
                node.level,
                sources.len()
            );
            mesh.name = key.clone();
            mesh.compute_bounds();
            let row = StaticRow::from_model(Mat4::IDENTITY, &mesh, 0., u32::MAX);
            let id = assets.insert_named(&key, mesh).id;
            *merged += 1;
            return Some(Proxy {
                mesh: id,
                origin,
                rows: vec![row],
                error,
            });
        }
        // A template shared by many cells still has per-instance culling.
        // Avoid making identical copies of this representation at parent levels.
        if node.level != 0 {
            return None;
        }
        let mesh = self.reduced?;
        let page = blocks().next()?;
        let rows = page
            .rows
            .iter()
            .map(|row| {
                StaticRow::from_model(
                    row.model_at(DVec3::ZERO),
                    &self.mesh,
                    row.radius_floor,
                    u32::MAX,
                )
            })
            .collect();
        Some(Proxy {
            mesh,
            origin: page.origin,
            rows,
            error,
        })
    }
}
fn append(out: &mut MeshAsset, mesh: &MeshAsset, m: Mat4) -> Option<()> {
    let det = m.determinant();
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let normal = m.inverse().transpose();
    let base = u32::try_from(out.positions.len()).ok()?;
    for (i, &p) in mesh.positions.iter().enumerate() {
        let n = mesh.normals.get(i).copied().unwrap_or([0., 1., 0.]);
        out.positions
            .push(m.transform_point3(Vec3::from_array(p)).to_array());
        out.normals.push(
            normal
                .transform_vector3(Vec3::from_array(n))
                .normalize_or_zero()
                .to_array(),
        );
        out.uvs.push(mesh.uvs.get(i).copied().unwrap_or_default());
    }
    for tri in mesh.indices.chunks_exact(3) {
        let mut t = [tri[0] + base, tri[1] + base, tri[2] + base];
        if det < 0. {
            t.swap(1, 2);
        }
        out.indices.extend(t);
    }
    Some(())
}
