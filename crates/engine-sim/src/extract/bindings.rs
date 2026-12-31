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
                && this.tick != 0
                && let Some(loc) = world.location(id)
            {
                this.dirty.insert(loc.block_id);
                if cut {
                    this.discontinuities.insert(id);
                }
            }
        };
        world
            .delta::<T>(self.tick)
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
        let switched = self.source != world.world_id();
        let mesh_delta = assets.poll_changes_of::<MeshAsset>(&mut self.mesh_cursor);
        let asm_delta =
            assets.poll_changes_of::<engine_assets::NaniteAssemblyAsset>(&mut self.assembly_cursor);
        // One journal poll serves ECS bounds and the FastGeo dependency index.
        // None denotes overflow of either typed journal.
        let updates =
            mesh_delta
                .as_slice()
                .zip(asm_delta.as_slice())
                .map(|(meshes, assemblies)| {
                    let mut sources = HashSet::with_capacity(meshes.len() + assemblies.len());
                    sources.extend(meshes.iter().copied().map(Source::Mesh));
                    sources.extend(assemblies.iter().copied().map(Source::Assembly));
                    sources
                });
        macro_rules! overflowed { ($($ty:ty),*) => { $(world.delta::<$ty>(self.tick).is_overflowed())||* }; }
        let rebuild = switched
            || overflowed!(
                MeshComponent,
                AssemblyComponent,
                MaterialComponent,
                MaterialInstanceComponent,
                TextureOverrideComponent,
                VisibilityComponent,
                DrawDistance,
                ShadowComponent,
                TintComponent,
                ClusterGeometryComponent,
                SkinComponent,
                BoneSocketAttachment,
                SkeletonComponent
            );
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
            rebuild && self.source != 0,
            |source| {
                if let Some(blocks) = self.dependents.get(&source) {
                    self.dirty.extend(blocks);
                }
            },
        );
        self.foliage_offsets = offsets;
        if rebuild {
            self.source = world.world_id();
            self.tick = 0;
            self.bindings.clear();
        }
        if self.tick == world.change_tick() {
            return updates;
        }
        macro_rules! field {
            ($ty:ty,$cut:expr,$($field:ident).+,$value:expr) => {
                self.project::<$ty>(world,assets,$cut,|b,next|{
                    let value=next.map($value).unwrap_or_else(|| Binding::default().$($field).+);
                    std::mem::replace(&mut b.$($field).+,value)!=value
                });
            };
        }
        field!(MeshComponent, true, mesh, |x| x.0);
        field!(AssemblyComponent, true, assembly, |x| x.0);
        field!(MaterialComponent, true, material.base, |x| x.0);
        field!(MaterialInstanceComponent, true, material.parameters, |x| x
            .0);
        field!(TextureOverrideComponent, true, material.textures, |x| x.0);
        field!(VisibilityComponent, true, visible, |x| x.0);
        field!(DrawDistance, false, distance, Some);
        field!(ShadowComponent, false, cast, |x| x.cast);
        field!(TintComponent, false, tint, |x| x.0);
        field!(ClusterGeometryComponent, true, geometry, |x| x);
        field!(SkinComponent, true, pose_source, |x| Some(x.pose_source));
        field!(SkeletonComponent, true, skeleton, |x| x.0);
        field!(BoneSocketAttachment, true, socket, |x| Some((
            x.parent,
            x.bone_index
        )));
        self.tick = world.change_tick();
        updates
    }
}
