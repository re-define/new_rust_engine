//! Serialized spawn data is decoded once. Live components reference assets in pools.
//! Spatial rows contain no mesh, material, skeleton or physics asset copies.
use super::{
    archetype::{ColumnSpec, Table, spec},
    *,
};
use crate::{LightComponent, world::EntityRegistry};
use engine_core::AssetId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameComponent(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeshComponent(pub AssetId);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssemblyComponent(pub AssetId);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkeletonComponent(pub AssetId);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicsProxyComponent(pub AssetId);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkinComponent {
    pub pose_source: EntityId,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaterialComponent(pub AssetId);
/// Parameter and texture set IDs are independent of the shared base material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MaterialInstanceComponent(pub AssetId);
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TextureOverrideComponent(pub AssetId);
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TintComponent(pub [f32; 4]);
impl Default for TintComponent {
    fn default() -> Self {
        Self([1.; 4])
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibilityComponent(pub bool);

/// Optional camera-distance falloff for ECS mesh and assembly instances.
/// World residency, simulation and skin ownership do not change at this edge.
/// Distance is measured from the placement pivot, so separate materials
/// sharing a transform enter and leave together.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DrawDistance {
    start_m: f32,
    end_m: f32,
}

impl DrawDistance {
    pub fn new(start_m: f32, end_m: f32) -> Option<Self> {
        (start_m >= 0. && start_m < end_m && end_m.is_finite()).then_some(Self { start_m, end_m })
    }

    /// Linear coverage phase. Only the transition band needs a square root.
    pub fn phase(self, distance_squared: f64) -> f32 {
        let start = f64::from(self.start_m);
        let end = f64::from(self.end_m);
        if distance_squared <= start * start {
            1.
        } else if distance_squared >= end * end {
            0.
        } else {
            ((end - distance_squared.sqrt()) / (end - start)) as f32
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowComponent {
    pub cast: bool,
}
pub use engine_assets::{ClusterGeometryComponent, GeometryMode};
// Serialized rows populate these columns directly, including invisible staged tables.
// The same descriptor guards storage policy selection before the first spawn.
pub(super) fn spawn_columns_for(key: usize) -> impl Iterator<Item = ColumnSpec> {
    type Entry = (usize, fn() -> ColumnSpec);
    const COLUMNS: &[Entry] = &[
        (1, spec::<MeshComponent>),
        (1 << 1, spec::<AssemblyComponent>),
        (0b11, spec::<VisibilityComponent>),
        (0b11, spec::<ShadowComponent>),
        (0b11, spec::<ClusterGeometryComponent>),
        (1 << 2, spec::<MaterialComponent>),
        (1 << 2, spec::<TintComponent>),
        (1 << 3, spec::<SkeletonComponent>),
        (1 << 3, spec::<SkinComponent>),
        (1 << 4, spec::<PhysicsProxyComponent>),
        (1 << 5, spec::<LightComponent>),
        (1 << 6, spec::<NameComponent>),
    ];
    COLUMNS
        .iter()
        .filter_map(move |&(mask, column)| (key & mask != 0).then(column))
}

pub(crate) fn is_spawn_column(ty: TypeId) -> bool {
    spawn_columns_for(usize::MAX).any(|(column, _, _)| ty == column)
}

pub(crate) fn descriptor_columns(d: &EntitySpawnDesc) -> impl Iterator<Item = TypeId> {
    spawn_columns_for(spawn_key(d)).map(|(column, _, _)| column)
}

/// One key per serialized signature. Slot zero means no component columns.
fn spawn_key(d: &EntitySpawnDesc) -> usize {
    let assembly = d.assembly.is_valid();
    let mesh = d.mesh.is_valid() && !assembly;
    let draw = mesh || assembly;
    let material = draw || d.material.is_valid() || d.tint != [1.; 4];
    let skeleton = d.skeleton.is_valid();
    let proxy = d.physics_proxy.is_valid();
    let light = d.light.is_some();
    let named = !d.name.is_empty();
    usize::from(mesh)
        | usize::from(assembly) << 1
        | usize::from(material) << 2
        | usize::from(skeleton) << 3
        | usize::from(proxy) << 4
        | usize::from(light) << 5
        | usize::from(named) << 6
}

impl Table {
    fn init<const STAGED: bool, T: Component>(&mut self, row: usize, value: T, tick: u64) {
        let col = self.cols.get_mut(TypeId::of::<T>()).unwrap();
        if STAGED {
            let values = super::archetype::values_mut::<T>(&mut *col.data);
            debug_assert_eq!(values.len(), row);
            values.push(value);
        } else {
            col.put(row, value, tick);
        }
    }

    fn populate<const STAGED: bool>(
        &mut self,
        key: usize,
        row: usize,
        id: EntityId,
        d: &mut EntitySpawnDesc,
        tick: u64,
    ) {
        let mesh = key & 1 != 0;
        let assembly = key & 2 != 0;
        let draw = mesh || assembly;
        let material = key & 4 != 0;
        let skeleton = key & 8 != 0;
        let proxy = key & 16 != 0;
        let named = key & 64 != 0;
        if mesh {
            self.init::<STAGED, _>(row, MeshComponent(d.mesh), tick);
        }
        if assembly {
            self.init::<STAGED, _>(row, AssemblyComponent(d.assembly), tick);
        }
        if draw {
            self.init::<STAGED, _>(
                row,
                VisibilityComponent(d.tags.contains(EntityTags::VISIBLE)),
                tick,
            );
            self.init::<STAGED, _>(
                row,
                ShadowComponent {
                    cast: d.tags.contains(EntityTags::CAST_SHADOW),
                },
                tick,
            );
            self.init::<STAGED, _>(row, ClusterGeometryComponent::from_tags(d.tags), tick);
        }
        if material {
            self.init::<STAGED, _>(row, MaterialComponent(d.material), tick);
            self.init::<STAGED, _>(row, TintComponent(d.tint), tick);
        }
        if skeleton {
            self.init::<STAGED, _>(row, SkeletonComponent(d.skeleton), tick);
            self.init::<STAGED, _>(row, SkinComponent { pose_source: id }, tick);
        }
        if proxy {
            self.init::<STAGED, _>(row, PhysicsProxyComponent(d.physics_proxy), tick);
        }
        if named {
            self.init::<STAGED, _>(row, NameComponent(std::mem::take(&mut d.name)), tick);
        }
        if let Some(light) = d.light {
            self.init::<STAGED, _>(row, light, tick);
        }
    }
}

impl Components {
    fn spawn_table(&mut self, key: usize) -> usize {
        let mut to = self.spawn_tables[key];
        if to == 0 {
            let columns: Vec<_> = spawn_columns_for(key).collect();
            to = self.target(0, &columns, None);
            self.spawn_tables[key] = to;
        }
        to
    }

    pub(crate) fn spawn_columns(
        &mut self,
        registry: &mut EntityRegistry,
        id: EntityId,
        d: &mut EntitySpawnDesc,
    ) {
        let key = spawn_key(d);
        if key == 0 {
            return;
        }
        let to = self.spawn_table(key);
        let tick = self.changes.advance();
        let (page, row) = self.relocate(registry, id, to);
        self.tables[to].pages[page].populate::<false>(key, row, id, d, tick);
    }
}

/// A single unpublished cell. Only the signature directory is shared with
/// the world. No temporary registry, tick journal, or cell hash per row.
pub(crate) struct StagedColumns {
    groups: Vec<(usize, Vec<Table>)>,
    by_key: [u8; 128],
}
impl Default for StagedColumns {
    fn default() -> Self {
        Self {
            groups: Vec::new(),
            by_key: [u8::MAX; 128],
        }
    }
}
impl StagedColumns {
    pub(crate) fn push(
        &mut self,
        c: &mut Components,
        coord: glam::IVec3,
        id: EntityId,
        d: &mut EntitySpawnDesc,
    ) {
        let key = spawn_key(d);
        if key == 0 {
            return;
        }
        let group = &mut self.by_key[key];
        if *group == u8::MAX {
            *group = self.groups.len() as u8;
            self.groups.push((c.spawn_table(key), Vec::new()));
        }
        let (index, pages) = &mut self.groups[*group as usize];
        let arch = &mut c.tables[*index];
        if pages
            .last()
            .is_none_or(|p| p.ids.len() == arch.page_capacity())
        {
            pages.push(arch.staging_page(coord, !pages.is_empty()));
        }
        let page = pages.last_mut().unwrap();
        let row = page.ids.len();
        page.ids.push(id);
        page.populate::<true>(key, row, id, d, 0);
    }

    pub(crate) fn cancel(self, c: &mut Components) {
        for (index, pages) in self.groups {
            for page in pages {
                c.tables[index].cache_empty(page);
            }
        }
    }

    pub(crate) fn publish(self, c: &mut Components, registry: &mut EntityRegistry) {
        let tick = c.changes.advance();
        for (index, pages) in self.groups {
            for page in pages {
                c.tables[index].publish(page, index, registry, tick);
            }
        }
    }
}
