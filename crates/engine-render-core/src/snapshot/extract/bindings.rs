//! Dense, generational projection of World columns. Only changed bindings
//! cross the ECS boundary. Static pages track the assets used for their bounds.
use super::*;
use engine_world::BoneSocketAttachment;

#[derive(Clone, Copy)]
pub(super) struct Binding {
    generation: u32,
    pub mesh: AssetId,
    pub assembly: AssetId,
    pub material: MaterialKey,
    pub geometry: ClusterGeometryComponent,
    pub visible: bool,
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
            mesh: AssetId::INVALID,
            assembly: AssetId::INVALID,
            material: Default::default(),
            geometry: Default::default(),
            visible: true,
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
        index: &mut HashMap<AssetId, HashSet<BlockId>>,
        bid: BlockId,
        assets: &[AssetId],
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
            let fresh = b.generation != id.generation;
            if fresh {
                *b = Binding {
                    generation: id.generation,
                    ..Default::default()
                };
            }
            if set(b, next)
                && this.tick != 0
                && let Some(loc) = world.location(id)
            {
                this.dirty.insert(loc.block_id);
                if cut {
                    this.discontinuities.insert(id);
                }
            }
        };
        if self.tick != 0
            && let Some(removed) = world.removed_since::<T>(self.tick)
        {
            for id in removed {
                update(self, id, None);
            }
        }
        for (id, &v) in world.query_changed::<T>(self.tick) {
            update(self, id, Some(v));
        }
    }
    pub(super) fn prepare(
        &mut self,
        world: &World,
        assets: &AssetRegistry,
        offsets: (Option<u32>, Option<u32>),
    ) {
        self.stats = Default::default();
        self.dirty.clear();
        self.discontinuities.clear();
        let switched = self.source != world.world_id();
        let (revision, changes) = assets.changes_since(self.asset_revision);
        macro_rules! missed { ($($ty:ty),*) => { $(world.removed_since::<$ty>(self.tick).is_none())||* }; }
        let rebuild = switched
            || missed!(
                MeshComponent,
                AssemblyComponent,
                MaterialComponent,
                MaterialInstanceComponent,
                TextureOverrideComponent,
                VisibilityComponent,
                ShadowComponent,
                TintComponent,
                ClusterGeometryComponent,
                SkinComponent,
                BoneSocketAttachment,
                SkeletonComponent
            );
        if rebuild || changes.is_none() || self.foliage_offsets != offsets {
            self.stats.retired = self.blocks.len();
            self.blocks.clear();
            self.dependents.clear();
        } else if let Some(updates) = changes {
            for asset in updates {
                if (asset.cast::<MeshAsset>().is_some()
                    || asset.cast::<engine_assets::NaniteAssemblyAsset>().is_some())
                    && let Some(blocks) = self.dependents.get(&asset.id)
                {
                    self.dirty.extend(blocks);
                }
            }
        }
        self.asset_revision = revision;
        self.foliage_offsets = offsets;
        if rebuild {
            self.source = world.world_id();
            self.tick = 0;
            self.bindings.clear();
        }
        if self.tick == world.change_tick() {
            return;
        }
        macro_rules! field {
            ($ty:ty,$cut:expr,$($field:ident).+,$value:expr) => {
                self.project::<$ty>(world,$cut,|b,next|{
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
    }
}
