//! Resolve mesh requirements per pose source, including off-camera parts used
//! by shadows and ray tracing. A missing asset must never narrow the plan.
use super::*;
#[cfg(test)]
mod tests;
use engine_assets::MeshAsset;
use engine_world::{
    AssemblyComponent, BoneSocketAttachment, MeshComponent, RelationshipTarget, SkeletonComponent,
    SkinComponent,
};
use std::collections::{HashSet, hash_map::Entry};

// A binding clone shares the immutable rig identity with the original. Only
// its LOD plans and attribute schema depend on the closed joint mask.
type Variants = HashMap<(AssetId, Box<[bool]>), Arc<SkeletonBankBinding>>;
type Silhouettes = HashMap<(AssetId, Box<[usize]>), Arc<SkeletonBankBinding>>;

#[derive(Clone)]
enum Selection {
    /// A declared mesh needs every joint up close. Normal distance policy applies.
    Base,
    /// A socket, collider, assembly or unreadable mesh needs an exact pose.
    Full,
    Narrow(Arc<SkeletonBankBinding>),
}

impl Selection {
    // A newly equipped mesh can ask for more bones even though both outfits
    // share the same distant plan. Reconcile the paused display in that case.
    fn expands(&self, previous: Option<&Self>) -> bool {
        match (self, previous) {
            (Self::Base | Self::Narrow(_), None) | (Self::Base, Some(Self::Narrow(_))) => true,
            (Self::Narrow(next), Some(Self::Narrow(old))) if !Arc::ptr_eq(next, old) => {
                let old = old.required_joints().expect("narrow plan");
                next.required_joints()
                    .expect("narrow plan")
                    .iter()
                    .any(|j| old.binary_search(j).is_err())
            }
            _ => false,
        }
    }
}

// Seed only for this rebuild. A newly seen outfit may precede the old
// representative in the roster, or outlive that representative's mesh.
fn silhouettes(variants: &Variants) -> Silhouettes {
    variants
        .iter()
        .filter_map(|(&(key, _), binding)| {
            let joints = binding.distant_lod_joints()?;
            Some(((key, Box::from(joints)), Arc::clone(binding)))
        })
        .collect()
}

fn share_distant(
    mut binding: SkeletonBankBinding,
    key: AssetId,
    base: &SkeletonBankBinding,
    silhouettes: &mut Silhouettes,
) -> Arc<SkeletonBankBinding> {
    if !binding.reuse_distant_lod(base)
        && let Some(joints) = binding.distant_lod_joints()
    {
        let entry = silhouettes.entry((key, Box::from(joints)));
        if let Entry::Occupied(previous) = &entry
            && binding.reuse_distant_lod(previous.get())
        {
            return Arc::new(binding);
        }
        // An occupied but incompatible entry belonged to another rig generation.
        return Arc::clone(entry.insert_entry(Arc::new(binding)).get());
    }
    Arc::new(binding)
}

#[derive(Default)]
pub(super) struct RigConsumers {
    source: u64,
    tick: u64,
    // Includes frozen owners still waiting for an unavailable skeleton.
    pub(super) tracked: HashSet<AssetId>,
    meshes: HashMap<AssetId, Option<Box<[usize]>>>,
    variants: Variants,
    owners: HashMap<EntityId, Selection>,
    pub(super) dirty: bool,
}
// Collect each mesh once, independent of the actor count and bone numbering.
// Treat incomplete or non-normalizable vertex data conservatively.
fn influences(mesh: &MeshAsset) -> Option<Box<[usize]>> {
    if mesh.joints.is_empty()
        || mesh.joints.len() != mesh.positions.len()
        || mesh.weights.len() != mesh.positions.len()
    {
        return None;
    }
    let mut used = Vec::new();
    for (joints, weights) in mesh.joints.iter().zip(&mesh.weights) {
        let mut weighted = false;
        for (&joint, &weight) in joints.iter().zip(weights) {
            if !weight.is_finite() || weight < 0. {
                return None;
            }
            if weight > 0. {
                let j = usize::from(joint);
                if used.len() <= j {
                    used.resize(j + 1, false);
                }
                used[j] = true;
                weighted = true;
            }
        }
        if !weighted {
            return None;
        }
    }
    Some(
        used.iter()
            .enumerate()
            .filter_map(|(j, &keep)| keep.then_some(j))
            .collect(),
    )
}

impl RigConsumers {
    pub(super) fn invalidate_mesh(&mut self, id: AssetId) {
        self.dirty |= self.meshes.remove(&id).is_some();
    }

    pub(super) fn resolve<'a>(
        &'a self,
        entity: EntityId,
        rig: &'a RigBinding,
    ) -> (&'a SkeletonBankBinding, bool) {
        match self.owners.get(&entity) {
            Some(Selection::Narrow(binding))
                if Arc::ptr_eq(&binding.label_binding, &rig.binding.label_binding) =>
            {
                (binding, false)
            }
            Some(Selection::Full | Selection::Narrow(_)) => (&rig.binding, true),
            Some(Selection::Base) | None => (&rig.binding, false),
        }
    }
    fn needs_refresh(&self, world: &World) -> bool {
        let tick = self.tick;
        let actor_part = |id| {
            world.component::<AgentActivity>(id).is_some()
                || world.component::<SkinComponent>(id).is_some()
        };
        self.dirty
            || self.source != world.world_id()
            || world.delta::<AgentActivity>(tick).has_added_or_removed()
            || world
                .delta::<SkeletonComponent>(tick)
                .has_any_matching(actor_part)
            || world.delta::<SkinComponent>(tick).has_any()
            || world
                .delta::<MeshComponent>(tick)
                .has_any_matching(actor_part)
            || world
                .delta::<AssemblyComponent>(tick)
                .has_any_matching(actor_part)
            || world.delta::<BoneSocketAttachment>(tick).has_any()
            || world.delta::<crate::BoneCollider>(tick).has_any()
    }
}

impl RigCache {
    pub(super) fn refresh_consumers(
        &mut self,
        world: &mut World,
        assets: &AssetRegistry,
        ids: &[EntityId],
        locomotion: &HashMap<AssetId, (Arc<MotionBank>, TraitStack)>,
        physical: &mut HashMap<EntityId, crate::physical::PhysicalPose>,
    ) -> Result<()> {
        if ids.is_empty() {
            self.entries = HashMap::new();
            self.consumers = RigConsumers::default();
            return Ok(());
        }
        if !self.consumers.needs_refresh(world) {
            self.consumers.tick = world.change_tick();
            return Ok(());
        }
        // Move forward only entries still referenced by this roster. An error
        // leaves a dirty cache, so the next tick cannot use a partial rebuild.
        let mut old = std::mem::take(&mut self.consumers);
        self.consumers.source = world.world_id();
        self.consumers.tick = world.change_tick();
        self.consumers.dirty = true;
        if old.source != self.consumers.source {
            old = RigConsumers::default();
        }
        let exact = exact_sources(world);
        let mut groups = HashMap::<_, Selection>::new();
        let mut silhouettes = silhouettes(&old.variants);
        for &id in ids {
            let Some(&SkeletonComponent(key)) = world.component::<SkeletonComponent>(id) else {
                continue;
            };
            // A sleeping actor has no ActorInput, yet its last palette can
            // still be visible. Rebind it on reload without admitting a job.
            // Leave cold, never-displayed rigs to the normal activation path.
            if key.is_valid()
                && !self.consumers.tracked.contains(&key)
                && (self.entries.contains_key(&key)
                    || world
                        .component::<UafInstance>(id)
                        .is_some_and(|a| !a.palette.is_empty()))
            {
                self.consumers.tracked.insert(key);
                self.ensure(assets, key, locomotion.get(&key).map(|s| &s.0));
            }
            let Some(rig) = self.entries.get(&key) else {
                continue;
            };
            let current = &mut self.consumers;
            if let Some(parts) = mesh_parts(world, id, &exact) {
                if !parts.is_empty() {
                    let selection = match groups.entry((key, parts)) {
                        Entry::Occupied(group) => group.get().clone(),
                        Entry::Vacant(group) => {
                            let selected = current.compile(
                                &mut old,
                                assets,
                                key,
                                rig,
                                &group.key().1,
                                &mut silhouettes,
                            )?;
                            group.insert(selected).clone()
                        }
                    };
                    current.owners.insert(id, selection);
                }
            } else {
                current.owners.insert(id, Selection::Full);
            }
            // Resolve before the previous slice is taken. Frozen actors must
            // not run Update, IK, animation clocks or notifications again.
            let (binding, force_full) = current.resolve(id, rig);
            let expand = current
                .owners
                .get(&id)
                .is_some_and(|s| s.expands(old.owners.get(&id)));
            let rebound = physical.get_mut(&id).is_some_and(|p| p.bind_rig(binding));
            let refresh = world
                .component::<UafInstance>(id)
                .is_some_and(|a| a.needs_display_refresh_for(binding, force_full || expand));
            if (refresh || rebound)
                && let Some(a) = world.component_mut::<UafInstance>(id)
            {
                if rebound {
                    // Ignore the asynchronous solve of the old rig on the
                    // first admitted job, even when this owner is asleep.
                    a.defer_display_reset();
                }
                if refresh {
                    a.complete_display(&rig.skeleton, binding, &rig.bank);
                }
            }
        }
        self.entries
            .retain(|k, _| self.consumers.tracked.contains(k));
        if self.entries.capacity() > self.entries.len().saturating_mul(4).max(64) {
            self.entries.shrink_to_fit();
        }
        self.consumers.dirty = false;
        Ok(())
    }
}

impl RigConsumers {
    fn compile(
        &mut self,
        old: &mut Self,
        assets: &AssetRegistry,
        key: AssetId,
        rig: &RigBinding,
        parts: &[AssetId],
        silhouettes: &mut Silhouettes,
    ) -> Result<Selection> {
        let count = rig.skeleton.joint_names.len();
        let Some(joints) = self.required(&mut old.meshes, assets, parts, count) else {
            return Ok(Selection::Full);
        };
        let mask = rig
            .binding
            .required_joint_mask(&rig.skeleton, joints.iter().copied())?;
        if mask.iter().all(|&keep| keep) {
            return Ok(Selection::Base);
        }
        let binding = match self.variants.entry((key, mask.into_boxed_slice())) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                // An asset ID may be reused after a skeleton or bank reload.
                let cached = old
                    .variants
                    .remove(entry.key())
                    .filter(|b| Arc::ptr_eq(&b.label_binding, &rig.binding.label_binding));
                let binding = match cached {
                    Some(binding) => binding,
                    None => share_distant(
                        rig.binding
                            .clone()
                            .with_required_joints(&rig.skeleton, joints)?,
                        key,
                        &rig.binding,
                        silhouettes,
                    ),
                };
                entry.insert(binding)
            }
        };
        Ok(Selection::Narrow(Arc::clone(binding)))
    }

    fn required(
        &mut self,
        previous: &mut HashMap<AssetId, Option<Box<[usize]>>>,
        assets: &AssetRegistry,
        parts: &[AssetId],
        count: usize,
    ) -> Option<Vec<usize>> {
        let mut required = Vec::new();
        for &id in parts {
            let indices = self.meshes.entry(id).or_insert_with(|| {
                previous.remove(&id).unwrap_or_else(|| {
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(id))?;
                    influences(&mesh)
                })
            });
            let indices = indices.as_deref()?;
            if indices.last().is_some_and(|&j| j >= count) {
                return None;
            }
            required.extend_from_slice(indices);
        }
        Some(required)
    }
}

fn exact_sources(world: &World) -> HashSet<EntityId> {
    let mut exact = HashSet::new();
    for (_, attachment) in world.query::<BoneSocketAttachment>() {
        let parent = attachment.parent;
        exact.insert(
            world
                .component::<SkinComponent>(parent)
                .map_or(parent, |s| s.pose_source),
        );
    }
    exact.extend(
        world
            .query::<crate::BoneCollider>()
            .map(|(_, body)| body.owner),
    );
    exact
}

// A part without a MeshComponent can be a transform-only parent. A declared
// mesh with no usable weights takes the full fallback in compile() instead.
fn mesh_parts(world: &World, owner: EntityId, exact: &HashSet<EntityId>) -> Option<Vec<AssetId>> {
    if exact.contains(&owner) {
        return None;
    }
    let mut meshes = Vec::new();
    let children = world
        .component::<engine_world::SkinChildren>(owner)
        .into_iter()
        .flat_map(|children| children.sources().iter().copied());
    for id in std::iter::once(owner).chain(children) {
        if world.component::<AssemblyComponent>(id).is_some() {
            return None;
        }
        if let Some(mesh) = world.component::<MeshComponent>(id) {
            meshes.push(mesh.0);
        }
    }
    meshes.sort_unstable();
    meshes.dedup();
    Some(meshes)
}
