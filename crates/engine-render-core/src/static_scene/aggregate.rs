//! Build real indexed HLOD meshes. A compatible instanced proxy can reuse one
//! simplified source when a merged mesh would cost more than the draw it saves.
pub(super) mod cache;
use super::{build::Family, *};
use engine_assets::{
    MaterialFlags, ShadingModel,
    dag_bvh::{MAX_MESHLET_TRIS, simplify_static_mesh},
};
use std::collections::HashMap;

/// UE 5.10 HLOD layer strategy recorded on each `StaticPage`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum HlodLayerType {
    /// Original or reduced per-instance drawing (hardware instancing / GPU-driven cluster culling).
    #[default]
    Instancing,
    /// Multiple sibling static placements merged into one cell-local indexed HLOD mesh.
    MergedMesh,
    /// QEM-simplified distant proxy mesh (instanced or merged across coarse tiles).
    SimplifiedMesh,
}

const MAX_MERGED_TRIANGLES: usize = 1 << crate::layout::VIS_DIRECT_PRIM_BITS;
const MAX_MERGED_ASSETS: usize = crate::GpuSceneCache::MAX_MESHES / 8;
/// Minimum source triangle count before QEM reduction runs (smaller meshes merge directly).
const MIN_SIMPLIFY_TRIANGLES: usize = 256;
/// Minimum source triangle count to replace unmerged per-instance NDAG draws with a
/// traditional indexed simplified proxy (smaller NDAG meshes stay clustered unless merged `>= 3`).
const MIN_UNMERGED_NDAG_SIMPLIFY_TRIS: usize = MAX_MESHLET_TRIS * 128;

#[derive(Default)]
pub(super) struct Templates(HashMap<(AssetId, AssetId), Option<Template>>);
// Relative placements identify the vertex/index payload. Materials and
// absolute locations are page bindings and deliberately excluded.
#[derive(Hash, PartialEq, Eq)]
struct Layout {
    mesh: AssetId,
    placements: Vec<[[u32; 4]; 3]>,
}
#[derive(Default)]
pub(super) struct Merged(HashMap<Layout, (AssetId, StaticRow)>);

pub(super) struct Template {
    mesh: Arc<MeshAsset>,
    reduced: Option<AssetId>,
    error: f32,
    source_triangles: usize,
}
pub(super) struct Proxy {
    pub mesh: AssetId,
    pub origin: DVec3,
    pub rows: Vec<StaticRow>,
    pub error: f32,
    pub layer_type: HlodLayerType,
}

impl Templates {
    pub fn get(
        &mut self,
        f: Family,
        assets: &AssetRegistry,
        cache: &mut ReductionCache,
    ) -> Result<Option<&Template>> {
        if f.wind {
            return Ok(None);
        }
        let material = assets.get(AssetHandle::<MaterialAsset>::new(f.material));
        if f.material.is_valid() && material.is_none()
            || material.as_ref().is_some_and(|m| {
                m.alpha_cutoff > 0.
                    || matches!(m.shading, ShadingModel::FOLIAGE | ShadingModel::WATER)
            })
        {
            return Ok(None);
        }
        let world_uv = material.as_ref().is_some_and(|m| {
            m.flags.contains(MaterialFlags::TRIPLANAR_LAYERS)
                && !m.flags.contains(MaterialFlags::VERTEX_PALETTE)
                && !m.flags.contains(MaterialFlags::UV_LUT)
        });
        let entry = self.0.entry((f.mesh, f.material));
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
        let triangles = mesh.indices.len() / 3;
        let candidate = if !mesh.joints.is_empty()
            || !mesh.weights.is_empty()
            || mesh.flags.0
                & (MeshFlags::PROXY_HLOD | MeshFlags::WATER | MeshFlags::TERRAIN_TRADITIONAL).0
                != 0
            || mesh.indices.is_empty()
        {
            None
        } else if triangles < MIN_SIMPLIFY_TRIANGLES {
            // Small meshes (<= 255 tris) merge directly without losing silhouette to QEM reduction.
            Some(Template {
                mesh,
                reduced: None,
                error: 0.,
                source_triangles: triangles,
            })
        } else {
            // UE 5.10 distant HLOD simplification for ALL mid-size and high-poly meshes (>= 256 tris),
            // eliminating the previous 129..=16,384 triangle dead-zone.
            let surface = material
                .as_ref()
                .map(|m| engine_assets::BakeSurface::new(m, assets));
            let key = surface.as_ref().map_or(0, |s| s.key());
            reduce(&mesh, surface.as_ref(), world_uv, cache)
                .map(|(mut reduced, error)| {
                    let name = format!("hlod/rigid/{:016x}/{key:016x}/{world_uv}", f.mesh.0);
                    reduced.name = name.clone();
                    let handle = assets.insert_named(&name, reduced);
                    Template {
                        mesh: assets.get(handle).unwrap(),
                        reduced: Some(handle.id),
                        error,
                        source_triangles: triangles,
                    }
                })
                .or_else(|| {
                    // If QEM rejects simplification (e.g., hard-edged box / low-redundancy mesh)
                    // and the mesh is modest, still allow multi-instance MergedMesh batching.
                    (triangles <= MAX_MESHLET_TRIS * 4).then_some(Template {
                        mesh,
                        reduced: None,
                        error: 0.,
                        source_triangles: triangles,
                    })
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
        bake_surface: None,
        flags: MeshFlags::PROXY_HLOD | MeshFlags(flags.0 & MeshFlags::UV_BAKED_VERTEX_ATTRS.0),
    }
}
fn reduce(
    source: &MeshAsset,
    surface: Option<&engine_assets::BakeSurface>,
    world_uv: bool,
    cache: &mut ReductionCache,
) -> Option<(MeshAsset, f32)> {
    let (result, error) = cache.reduce(source, surface, world_uv)?;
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
        merged: &mut Merged,
    ) -> Option<Proxy> {
        let blocks = || sources.iter().map(|&i| &pages[i as usize]);
        let count = blocks().map(|p| p.rows.len()).sum::<usize>();
        let error = blocks()
            .map(|p| self.error * p.max_scale)
            .fold(0_f32, f32::max);
        let triangles = self.mesh.indices.len() / 3;
        if count >= 3 && count <= MAX_MERGED_TRIANGLES / triangles {
            let origin = (node.min + node.max) * 0.5;
            let first = blocks().next()?;
            let mut layout = Layout {
                mesh: self.reduced.unwrap_or(first.mesh),
                placements: Vec::with_capacity(count),
            };
            for p in blocks() {
                for row in &p.rows {
                    let transform = mat4_to_rows3(row.model_at(p.origin - origin));
                    layout
                        .placements
                        .push(transform.map(|r| r.map(f32::to_bits)));
                }
            }
            if let Some(&(mesh, row)) = merged.0.get(&layout) {
                return Some(Proxy {
                    mesh,
                    origin,
                    rows: vec![row],
                    error,
                    layer_type: if self.reduced.is_some() {
                        HlodLayerType::SimplifiedMesh
                    } else {
                        HlodLayerType::MergedMesh
                    },
                });
            }
            if merged.0.len() < MAX_MERGED_ASSETS {
                let mut mesh = empty(self.mesh.flags);
                for p in blocks() {
                    for row in &p.rows {
                        append(&mut mesh, &self.mesh, row.model_at(p.origin - origin))?;
                    }
                }
                let key = format!(
                    "hlod/merged/{:016x}/{}/{}",
                    layout.mesh.0, first.id, node.level
                );
                mesh.name = key.clone();
                mesh.compute_bounds();
                let row = StaticRow::from_model(Mat4::IDENTITY, &mesh, 0., u32::MAX);
                let id = assets.insert_named(&key, mesh).id;
                merged.0.insert(layout, (id, row));
                return Some(Proxy {
                    mesh: id,
                    origin,
                    rows: vec![row],
                    error,
                    layer_type: if self.reduced.is_some() {
                        HlodLayerType::SimplifiedMesh
                    } else {
                        HlodLayerType::MergedMesh
                    },
                });
            }
        }
        // A template shared by many cells still has per-instance culling.
        // Avoid making identical copies of this representation at parent levels.
        if node.level != 0 {
            return None;
        }
        let mesh = self.reduced?;
        let page = blocks().next()?;
        // Unmerged per-instance traditional proxies save zero draw rows. Keep mid-size NDAG
        // meshes on hardware cluster LOD + BVH8 culling unless they merge (>= 3) or exceed
        // `MIN_UNMERGED_NDAG_SIMPLIFY_TRIS` (16,384 tris).
        if page.policy.mode != GeometryMode::Traditional
            && self.source_triangles <= MIN_UNMERGED_NDAG_SIMPLIFY_TRIS
        {
            return None;
        }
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
            layer_type: HlodLayerType::SimplifiedMesh,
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
