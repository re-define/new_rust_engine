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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaterialInstanceComponent(pub AssetId);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq)]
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
impl Table {
    fn init<T: Component>(&mut self, row: usize, v: T, tick: u64) {
        self.cols
            .get_mut(TypeId::of::<T>())
            .unwrap()
            .put(row, v, tick);
    }
}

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

impl Components {
    /// Cache the union signature. Publishing a row never creates intermediate
    /// archetypes and a staged layer uses its own invisible component pages.
    pub(crate) fn spawn_columns(
        &mut self,
        registry: &mut EntityRegistry,
        id: EntityId,
        d: &mut EntitySpawnDesc,
    ) {
        let assembly = d.assembly.is_valid();
        let mesh = d.mesh.is_valid() && !assembly;
        let draw = mesh || assembly;
        let material = draw || d.material.is_valid() || d.tint != [1.; 4];
        let skeleton = d.skeleton.is_valid();
        let proxy = d.physics_proxy.is_valid();
        let light = d.light.is_some();
        let named = !d.name.is_empty();
        let key = usize::from(mesh)
            | usize::from(assembly) << 1
            | usize::from(material) << 2
            | usize::from(skeleton) << 3
            | usize::from(proxy) << 4
            | usize::from(light) << 5
            | usize::from(named) << 6;
        if key == 0 {
            return;
        }
        let mut to = self.spawn_tables[key];
        if to == 0 {
            let columns: Vec<_> = spawn_columns_for(key).collect();
            to = self.target(0, &columns, None);
            self.spawn_tables[key] = to;
        }
        let tick = self.changes.advance();
        let (page, row) = self.relocate(registry, id, to);
        let t = &mut self.tables[to].pages[page];
        if mesh {
            t.init(row, MeshComponent(d.mesh), tick);
        }
        if assembly {
            t.init(row, AssemblyComponent(d.assembly), tick);
        }
        if draw {
            t.init(
                row,
                VisibilityComponent(d.tags.contains(EntityTags::VISIBLE)),
                tick,
            );
            t.init(
                row,
                ShadowComponent {
                    cast: d.tags.contains(EntityTags::CAST_SHADOW),
                },
                tick,
            );
            t.init(row, ClusterGeometryComponent::from_tags(d.tags), tick);
        }
        if material {
            t.init(row, MaterialComponent(d.material), tick);
            t.init(row, TintComponent(d.tint), tick);
        }
        if skeleton {
            t.init(row, SkeletonComponent(d.skeleton), tick);
            t.init(row, SkinComponent { pose_source: id }, tick);
        }
        if proxy {
            t.init(row, PhysicsProxyComponent(d.physics_proxy), tick);
        }
        if named {
            t.init(row, NameComponent(std::mem::take(&mut d.name)), tick);
        }
        if let Some(light) = d.light {
            t.init(row, light, tick);
        }
    }
    pub(crate) fn publish_columns(&mut self, source: Components, registry: &mut EntityRegistry) {
        let tick = self.changes.advance();
        for archetype in source.tables.into_iter().skip(1) {
            let to = self.target(0, &archetype.layout, None);
            for page in archetype.pages.into_iter().filter(|p| !p.ids.is_empty()) {
                self.tables[to].publish(page, to, registry, tick);
            }
        }
    }
}
