//! Dense, generational projection of World columns. Only changed bindings
//! cross the ECS boundary. Static pages track the assets used for their bounds.
use super::*;
use engine_assets::{MaterialKey, MeshAsset};
use engine_core::AssetId;
use engine_world::{
    AssemblyComponent, BoneSocketAttachment, ClusterGeometryComponent, DrawDistance,
    MaterialComponent, MaterialInstanceComponent, MeshComponent, ShadowComponent,
    SkeletonComponent, SkinComponent, TextureOverrideComponent, TintComponent, VisibilityComponent,
};

#[derive(Clone, Copy)]
pub(super) struct Binding {
    generation: u32,
    mesh: AssetId,
    assembly: AssetId,
    pub bounds: Option<geometry::BoundsSlot>,
    pub material: MaterialKey,
    pub geometry: ClusterGeometryComponent,
    pub visible: bool,
    pub distance: Option<DrawDistance>,
    pub cast: bool,
    pub tint: [f32; 4],
    pub pose_source: Option<EntityId>,
    pub socket: Option<(EntityId, u16)>,
    skeleton: AssetId,
}
impl Default for Binding {
    fn default() -> Self {
        Self {
            generation: 0,
            bounds: None,
            mesh: AssetId::INVALID,
            assembly: AssetId::INVALID,
            material: Default::default(),
            geometry: Default::default(),
            visible: true,
            distance: None,
            cast: false,
            tint: [1.; 4],
            pose_source: None,
            socket: None,
            skeleton: AssetId::INVALID,
        }
    }
}
impl RenderWorld {
    pub(super) fn binding(&self, id: EntityId) -> Option<&Binding> {
        self.bindings
            .get(id.index as usize)
            .filter(|b| b.generation == id.generation)
    }
    pub(super) fn remove_links(
        index: &mut HashMap<Source, HashSet<BlockId>>,
        bid: BlockId,
        assets: &[Source],
    ) {
        for id in assets {
            if let Some(blocks) = index.get_mut(id) {
                blocks.remove(&bid);
                if blocks.is_empty() {
                    index.remove(id);
                }
            }
        }
    }
    fn project<T: engine_world::Component + Copy>(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        since: u64,
        cut: bool,
        set: impl Fn(&mut Binding, Option<T>) -> bool,
    ) {
        let update = |this: &mut Self, id: EntityId, next: Option<T>| {
            let i = id.index as usize;
            if next.is_none() && this.binding(id).is_none() {
                return;
            }
            if this.bindings.len() <= i {
                this.bindings.resize(i + 1, Binding::default());
            }
            let b = &mut this.bindings[i];
            let old = Source::new(b.mesh, b.assembly);
            let fresh = b.generation != id.generation;
            if fresh {
                *b = Binding {
                    generation: id.generation,
                    bounds: b.bounds,
                    ..Default::default()
                };
            }
            let changed = set(b, next);
            let source = Source::new(b.mesh, b.assembly);
            if source != old {
                b.bounds = this.bounds.rebind(b.bounds, source, assets);
            }
            if changed
                && since != 0
                && let Some(loc) = world.location(id)
            {
                this.dirty.insert(loc.block_id);
                if cut {
                    this.discontinuities.insert(id);
                }
            }
        };
        world
            .delta::<T>(since)
            .apply(|id, next| update(self, id, next.copied()));
    }
    pub(super) fn prepare(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        offsets: (Option<u32>, Option<u32>),
    ) -> Option<HashSet<Source>> {
        self.stats = Default::default();
        self.dirty.clear();
        self.discontinuities.clear();
        let mesh_delta = assets.poll_changes_of::<MeshAsset>(&mut self.mesh_cursor);
        let asm_delta =
            assets.poll_changes_of::<engine_assets::NaniteAssemblyAsset>(&mut self.assembly_cursor);
        // Companions share the primary mesh key in the FastGeo dependency index.
        let foliage_delta =
            assets.poll_changes_of::<engine_assets::FoliageGeometry>(&mut self.foliage_cursor);
        // None denotes overflow of any typed journal.
        let updates = mesh_delta
            .as_slice()
            .zip(asm_delta.as_slice())
            .zip(foliage_delta.as_slice())
            .map(|((meshes, assemblies), foliage)| {
                let mut sources = HashSet::with_capacity(meshes.len() + assemblies.len());
                sources.extend(meshes.iter().chain(foliage).copied().map(Source::Mesh));
                sources.extend(assemblies.iter().copied().map(Source::Assembly));
                sources
            });
        // A single list drives both gap detection and projection. Adding a binding
        // can no longer leave its removal journal out of the rebuild decision.
        macro_rules! bindings {
            ($visit:ident) => {{
                $visit!(MeshComponent, true, mesh, |x| x.0);
                $visit!(AssemblyComponent, true, assembly, |x| x.0);
                $visit!(MaterialComponent, true, material.base, |x| x.0);
                $visit!(MaterialInstanceComponent, true, material.parameters, |x| x
                    .0);
                $visit!(TextureOverrideComponent, true, material.textures, |x| x.0);
                $visit!(VisibilityComponent, true, visible, |x| x.0);
                $visit!(DrawDistance, false, distance, Some);
                $visit!(ShadowComponent, false, cast, |x| x.cast);
                $visit!(TintComponent, false, tint, |x| x.0);
                $visit!(ClusterGeometryComponent, true, geometry, |x| x);
                $visit!(SkinComponent, true, pose_source, |x| Some(x.pose_source));
                $visit!(SkeletonComponent, true, skeleton, |x| x.0);
                $visit!(BoneSocketAttachment, true, socket, |x| Some((
                    x.parent,
                    x.bone_index
                )));
            }};
        }
        let mut window = self.cursor.poll(world);
        macro_rules! watch {
            ($ty:ty, $($rest:tt)*) => {
                window = window.watch::<$ty>()
            };
        }
        bindings!(watch);
        let rebuild = window.rebuild();
        let since = window.since();
        if rebuild || updates.is_none() || self.foliage_offsets != offsets {
            self.stats.retired = self.blocks.len();
            self.blocks.clear();
            self.dependents.clear();
        }
        if rebuild {
            self.bounds = BoundsPool::default();
        }
        self.bounds.begin_frame(
            assets,
            updates.as_ref(),
            rebuild && self.cursor.source().is_some(),
            |source| {
                if let Some(blocks) = self.dependents.get(&source) {
                    self.dirty.extend(blocks);
                }
            },
        );
        self.foliage_offsets = offsets;
        if rebuild {
            self.bindings.clear();
        }
        if since == world.change_tick() {
            self.cursor = window.commit();
            return updates;
        }
        macro_rules! field {
            ($ty:ty,$cut:expr,$($field:ident).+,$value:expr) => {
                self.project::<$ty>(world,assets,since,$cut,|b,next|{
                    let value=next.map($value).unwrap_or_else(|| Binding::default().$($field).+);
                    std::mem::replace(&mut b.$($field).+,value)!=value
                });
            };
        }
        bindings!(field);
        self.cursor = window.commit();
        updates
    }
}
