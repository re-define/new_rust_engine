//! Project all consumers of a shared rig, including off-camera meshes used
//! by shadows and ray tracing. A missing asset must never narrow the plan.
use super::*;
#[cfg(test)]
mod tests;
use engine_assets::MeshAsset;
use engine_world::{
    AssemblyComponent, BoneSocketAttachment, Component, MeshComponent, SkeletonComponent,
    SkinComponent,
};
use std::collections::HashSet;

#[derive(Default)]
pub(crate) struct RigConsumers {
    source: u64,
    tick: u64,
    fallback: Option<AssetId>,
    meshes: HashMap<AssetId, Option<Box<[usize]>>>,
    /// Specific actors requiring full-skeleton FK (`BoneCollider` or `AssemblyComponent`),
    /// allowing sibling actors sharing the same skeleton to retain reduced skeletal LOD.
    full_skeleton_actors: HashSet<EntityId>,
    pub(super) dirty: bool,
}

#[derive(Default)]
struct Demand {
    complete: bool,
    actors: HashSet<EntityId>,
    full_actors: HashSet<EntityId>,
    meshes: HashSet<AssetId>,
    sockets: Vec<usize>,
}

fn changed<T: Component>(world: &World, tick: u64, relevant: impl Fn(EntityId) -> bool) -> bool {
    world
        .removed_since::<T>(tick)
        .is_none_or(|mut r| r.any(&relevant))
        || world.query_changed::<T>(tick).any(|(id, _)| relevant(id))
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

    pub(super) fn needs_full_skeleton(&self, entity: EntityId) -> bool {
        self.full_skeleton_actors.contains(&entity)
    }

    fn needs_refresh(&self, world: &World, fallback: Option<AssetId>) -> bool {
        let tick = self.tick;
        let actor_part = |id| {
            world.component::<AgentActivity>(id).is_some()
                || world.component::<SkinComponent>(id).is_some()
        };
        self.dirty
            || self.source != world.world_id()
            || self.fallback != fallback
            || world.query_added::<AgentActivity>(tick).next().is_some()
            || world
                .removed_since::<AgentActivity>(tick)
                .is_none_or(|mut r| r.next().is_some())
            || changed::<SkeletonComponent>(world, tick, actor_part)
            || changed::<SkinComponent>(world, tick, |_| true)
            || changed::<MeshComponent>(world, tick, actor_part)
            || changed::<AssemblyComponent>(world, tick, actor_part)
            || changed::<BoneSocketAttachment>(world, tick, |_| true)
            || changed::<crate::BoneCollider>(world, tick, |_| true)
    }

    pub(super) fn refresh(
        &mut self,
        world: &mut World,
        assets: &AssetRegistry,
        ids: &[EntityId],
        fallback: Option<AssetId>,
        rigs: &mut HashMap<AssetId, RigBinding>,
    ) -> Result<()> {
        if rigs.is_empty() {
            self.meshes.clear();
            return Ok(());
        }
        let rebuild = self.needs_refresh(world, fallback);
        self.tick = world.change_tick();
        if !rebuild {
            return Ok(());
        }
        self.source = world.world_id();
        self.fallback = fallback;
        self.dirty = false;
        let demand = collect(world, ids, fallback, |id| rigs.contains_key(&id));
        self.full_skeleton_actors.clear();
        for set in demand.values() {
            self.full_skeleton_actors
                .extend(set.full_actors.iter().copied());
        }
        self.meshes
            .retain(|id, _| demand.values().any(|set| set.meshes.contains(id)));
        for (key, rig) in rigs.iter_mut() {
            let joints = demand
                .get(key)
                .and_then(|set| self.required(set, assets, rig.skeleton.joint_names.len()));
            if let Some(joints) = joints {
                rig.binding.set_required_joints(&rig.skeleton, joints)?;
            } else {
                rig.binding.use_full_skeleton();
            }
        }
        // Reconcile even sleeping actors when demand grows. Do this before
        // taking the previous frame's slices and without stepping their graph.
        for &id in ids {
            let key = world
                .component::<SkeletonComponent>(id)
                .map(|s| s.0)
                .filter(|id| id.is_valid())
                .or(fallback);
            let force_full = self.needs_full_skeleton(id);
            if let Some(rig) = key.and_then(|key| rigs.get(&key))
                && world
                    .component::<UafInstance>(id)
                    .is_some_and(|a| a.needs_display_refresh_for(&rig.binding, force_full))
                && let Some(a) = world.component_mut::<UafInstance>(id)
            {
                a.complete_display(&rig.skeleton, &rig.binding);
            }
        }
        Ok(())
    }

    fn required(
        &mut self,
        set: &Demand,
        assets: &AssetRegistry,
        count: usize,
    ) -> Option<Vec<usize>> {
        let all_full =
            !set.actors.is_empty() && set.actors.iter().all(|a| set.full_actors.contains(a));
        if set.complete || all_full || set.meshes.is_empty() {
            return None;
        }
        let mut required = set.sockets.clone();
        for &id in &set.meshes {
            let indices = self.meshes.entry(id).or_insert_with(|| {
                let mesh = assets.get(AssetHandle::<MeshAsset>::new(id))?;
                influences(&mesh)
            });
            required.extend_from_slice(indices.as_deref()?);
        }
        required.iter().all(|&j| j < count).then_some(required)
    }
}

fn collect(
    world: &World,
    ids: &[EntityId],
    fallback: Option<AssetId>,
    loaded: impl Fn(AssetId) -> bool,
) -> HashMap<AssetId, Demand> {
    let mut demand = HashMap::<AssetId, Demand>::new();
    let mut skeletons = world.column_reader::<SkeletonComponent>();
    let mut rig_of = |owner| {
        skeletons(owner)
            .map(|s| s.0)
            .filter(|id| id.is_valid())
            .or(fallback)
            .filter(|s| loaded(*s))
    };
    {
        let mut meshes = world.column_reader::<MeshComponent>();
        let mut part = |id, owner| {
            let Some(key) = rig_of(owner) else {
                return;
            };
            let set = demand.entry(key).or_default();
            set.actors.insert(owner);
            if world.component::<AssemblyComponent>(id).is_some() {
                set.full_actors.insert(owner);
            }
            if let Some(mesh) = meshes(id) {
                set.meshes.insert(mesh.0);
            }
        };
        for &id in ids {
            part(id, id);
        }
        for (id, skin) in world.query::<SkinComponent>() {
            part(id, skin.pose_source);
        }
    }
    for (_, attachment) in world.query::<BoneSocketAttachment>() {
        let parent = attachment.parent;
        let source = world
            .component::<SkinComponent>(parent)
            .map_or(parent, |s| s.pose_source);
        if let Some(key) = rig_of(source) {
            demand
                .entry(key)
                .or_default()
                .sockets
                .push(usize::from(attachment.bone_index));
        }
    }
    for (_, body) in world.query::<crate::BoneCollider>() {
        if let Some(key) = rig_of(body.owner) {
            demand
                .entry(key)
                .or_default()
                .full_actors
                .insert(body.owner);
        }
    }
    demand
}
