//! Optional bone bodies. Simulation never writes the actor's Mover root or UAF source pose.
//!
//! Physics simulation runs asynchronously (1-frame pipeline), so `PhysicalPose` tracks the
//! root transform submitted alongside each physics frame and converts solved dynamic bone
//! transforms back to actor-local space using that matching root before blending onto the
//! current frame's animated parent hierarchy.
use crate::AgentActivity;
use engine_assets::SkeletonAsset;
use engine_core::{EntityId, EntityTags};
use engine_physics::{JointDrive, JointLink, PhysicsInputBuffer};
use engine_uaf::{AbstractSkeletonLabelBinding, ContactReport, FullBodyRig, SkeletonBankBinding};
use engine_world::{MessageCursor, PhysicsActivityEvent, Relationship, RelationshipTarget, World};
use glam::{DVec3, Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, Debug)]
pub struct BoneCollider {
    pub owner: EntityId,
    pub joint: usize,
    /// Dynamic body contribution to the displayed pose.
    pub weight: f32,
    /// Zero stiffness and damping give a freely swinging joint.
    pub stiffness: f32,
    pub damping: f32,
}

/// Automatically maintained inverse index of `BoneCollider` bodies attached to an actor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoneColliders(pub Vec<EntityId>);

impl Relationship for BoneCollider {
    type Target = BoneColliders;
    #[inline]
    fn target(&self) -> EntityId {
        self.owner
    }
    const CASCADE_DESPAWN: bool = true;
    const ACYCLIC: bool = true;
}

impl RelationshipTarget for BoneColliders {
    type Relationship = BoneCollider;
    fn add_source(&mut self, source: EntityId) {
        if !self.0.contains(&source) {
            self.0.push(source);
        }
    }
    fn remove_source(&mut self, source: EntityId) -> bool {
        if let Some(i) = self.0.iter().position(|&id| id == source) {
            self.0.swap_remove(i);
            true
        } else {
            false
        }
    }
    #[inline]
    fn sources(&self) -> &[EntityId] {
        &self.0
    }
}

#[derive(Default)]
pub struct PhysicalPose {
    bindings: Vec<(EntityId, BoneCollider)>,
    rig: Option<Weak<AbstractSkeletonLabelBinding>>,
    source: Vec<Mat4>,
    displayed: Vec<Mat4>,
    order: Vec<usize>,
    parent_inv_cache: Vec<Option<Mat4>>,
    /// Authoritative actor root `(origin, rot, scale)` submitted in Frame N's `prepare_targets`.
    submitted_root: Option<(DVec3, Quat, Vec3)>,
    /// Authoritative actor root corresponding to the async Frame N-1 solve currently in `World`.
    prev_submitted_root: Option<(DVec3, Quat, Vec3)>,
    pub previous: Vec<Mat4>,
}

/// Safe TRS decomposition avoiding panics on degenerate/negative determinants.
fn safe_decompose(m: Mat4) -> Option<(Vec3, Quat, Vec3)> {
    let det = m.determinant();
    if !det.is_finite() || det.abs() < 1e-10 {
        return None;
    }
    let sx = m.x_axis.truncate().length();
    let sy = m.y_axis.truncate().length();
    let sz = m.z_axis.truncate().length();
    if sx < 1e-6 || sy < 1e-6 || sz < 1e-6 {
        return None;
    }
    let sign = if det < 0.0 { -1.0 } else { 1.0 };
    let scale = Vec3::new(sx * sign, sy, sz);
    let rot_mat = glam::Mat3::from_cols(
        m.x_axis.truncate() / scale.x,
        m.y_axis.truncate() / scale.y,
        m.z_axis.truncate() / scale.z,
    );
    let rot = Quat::from_mat3(&rot_mat).normalize();
    let pos = m.w_axis.truncate();
    rot.is_finite().then_some((scale, rot, pos))
}

/// Canonicalize quaternion to the `w >= 0` hemisphere.
#[inline]
fn canonical_quat(q: Quat) -> Quat {
    let q = q.normalize();
    if q.w < 0.0 { -q } else { q }
}

/// Compute a parent-before-child evaluation order even for glTF skeletons whose
/// joint indices are not strictly topologically sorted.
fn fill_topological_order(parents: &[Option<u16>], out: &mut Vec<usize>) {
    out.clear();
    let n = parents.len();
    out.reserve(n);
    let mut state = vec![0u8; n]; // 0 = unvisited, 1 = visiting, 2 = done
    let mut stack = Vec::with_capacity(n);
    for root in 0..n {
        if state[root] != 0 {
            continue;
        }
        stack.push((root, false));
        while let Some((node, expanded)) = stack.pop() {
            if expanded {
                if state[node] != 2 {
                    state[node] = 2;
                    out.push(node);
                }
                continue;
            }
            if state[node] != 0 {
                continue;
            }
            state[node] = 1;
            stack.push((node, true));
            if let Some(p) = parents[node] {
                let p = usize::from(p);
                if p < n && state[p] == 0 {
                    stack.push((p, false));
                }
            }
        }
    }
}

pub fn reconcile(
    world: &mut World,
    poses: &mut HashMap<EntityId, PhysicalPose>,
    tick: &mut u64,
    physics_cursor: &mut MessageCursor<PhysicsActivityEvent>,
    changed: &[EntityId],
) {
    let since = *tick;
    *tick = world.change_tick();
    let missed = world.messages_missed(physics_cursor);
    // A membership change can affect joint ownership. Otherwise visit only
    // bodies whose owner changed activity or received a physics activity event.
    let rebuild = missed
        || world.delta::<BoneCollider>(since).has_any()
        || world.delta::<AgentActivity>(since).has_removed();
    if !rebuild {
        if poses.is_empty() {
            let _ = world.read_messages(physics_cursor).count();
            return;
        }
        let mut owners = std::collections::BTreeSet::new();
        for &owner in changed {
            if poses.contains_key(&owner) {
                owners.insert(owner.to_u64());
            }
        }
        for ev in world.read_messages(physics_cursor) {
            if let Some(b) = world.component::<BoneCollider>(ev.entity) {
                owners.insert(b.owner.to_u64());
            }
        }
        if owners.is_empty() {
            return;
        }
        for raw in owners {
            let id = EntityId::from_u64(raw);
            if let Some(pose) = poses.get(&id)
                && let Some(active) = world
                    .component::<AgentActivity>(id)
                    .map(|a| a.systems.physics)
            {
                for &(body, _) in &pose.bindings {
                    world.set_entity_sim_active(body, active);
                }
            }
        }
        return;
    }
    let _ = world.read_messages(physics_cursor).count();
    for state in poses.values_mut() {
        state.bindings.clear();
    }
    let mut changes = vec![];
    for (body, &binding) in world.query::<BoneCollider>() {
        if body == binding.owner {
            continue;
        }
        let active = world
            .component::<AgentActivity>(binding.owner)
            .map(|a| a.systems.physics);
        if let Some(enabled) = active {
            poses
                .entry(binding.owner)
                .or_default()
                .bindings
                .push((body, binding));
            if world
                .get_row(body)
                .is_some_and(|r| r.tags.contains(EntityTags::PHYSICS_ACTIVE) == enabled)
            {
                continue;
            }
        }
        changes.push((body, active));
    }
    for (body, active) in changes {
        if let Some(enabled) = active {
            world.set_entity_sim_active(body, enabled);
        } else {
            world.despawn(body);
        }
    }
    poses.retain(|_, p| !p.bindings.is_empty());
}

pub struct PoseConstraints<'a> {
    pub rig: Option<&'a FullBodyRig>,
    pub contacts: &'a ContactReport,
    pub reset: bool,
    /// True only when `PhysicsSimulation` synchronously completed this frame (`TimeMode::SingleStep`).
    /// On normal async frames (`false`), solved dynamic bodies belong to Frame `N-1`.
    pub sync_step: bool,
}

impl PhysicalPose {
    /// LOD variants share the binding identity. A replacement rig can have the
    /// same joint count but a different hierarchy, bind pose or channel order.
    pub(crate) fn bind_rig(&mut self, binding: &SkeletonBankBinding) -> bool {
        if self
            .rig
            .as_ref()
            .is_some_and(|old| std::ptr::eq(old.as_ptr(), Arc::as_ptr(&binding.label_binding)))
        {
            return false;
        }
        let replaced = self.rig.is_some();
        // Collider ownership belongs to ECS. All pose buffers and submitted
        // roots belong to the previous rig, including the frozen display.
        *self = Self {
            bindings: std::mem::take(&mut self.bindings),
            rig: Some(Arc::downgrade(&binding.label_binding)),
            ..Self::default()
        };
        replaced
    }

    /// No pose job runs for a warm, frozen actor. Move the last solved bodies
    /// with its feet, preserving their offsets and rotations, including ragdolls.
    pub(crate) fn teleport_frozen(
        &mut self,
        world: &mut World,
        target: DVec3,
        input: &mut PhysicsInputBuffer,
        mut invalidate: impl FnMut(EntityId),
    ) {
        let Some(owner) = self.bindings.first().map(|(_, b)| b.owner) else {
            return;
        };
        let Some(origin) = world.world_position(owner) else {
            return;
        };
        let delta = target - origin;
        if let Some((position, _, _)) = &mut self.submitted_root {
            *position = target;
        }
        self.prev_submitted_root = self.submitted_root;
        for &(id, _) in &self.bindings {
            let Some(body) = world.spatial_sample(id) else {
                continue;
            };
            let pos = body.position + delta;
            invalidate(id);
            world.set_world_transform(id, pos, body.rotation, None);
            if body.activity.physics {
                input.teleports.push((id, pos));
            }
        }
    }

    fn fill_source_poses(&mut self, palette: &[Mat4], bind_model: &[Mat4]) {
        self.source.clear();
        self.source
            .extend(palette.iter().zip(bind_model).map(|(skin, bm)| *skin * *bm));
    }

    /// PrePhysics phase: extracts model-space source bone poses from the evaluated UAF palette
    /// using precomputed `bind_model` (avoiding per-frame matrix inversions) and submits
    /// kinematic bone targets, teleports, and canonicalized dynamic `JointDrive` motors.
    pub fn prepare_targets(
        &mut self,
        world: &World,
        bind_model: &[Mat4],
        palette: &[Mat4],
        input: &mut PhysicsInputBuffer,
        reset: bool,
    ) {
        let Some(owner) = self.bindings.first().map(|(_, b)| b.owner) else {
            return;
        };
        let Some(activity) = world.component::<AgentActivity>(owner) else {
            return;
        };
        if !activity.systems.physics {
            self.source.clear();
            self.submitted_root = None;
            self.prev_submitted_root = None;
            return;
        }
        let Some(row) = world.get_row(owner) else {
            return;
        };
        let origin = world.world_position(owner).unwrap();
        let root = row.transform.rot().normalize();
        let scale = row.transform.scl();
        if scale.abs().min_element() < 1e-6 || bind_model.len() != palette.len() {
            self.source.clear();
            return;
        }
        let current_root = (origin, root, scale);
        self.prev_submitted_root = if reset {
            Some(current_root)
        } else {
            self.submitted_root.or(Some(current_root))
        };
        self.submitted_root = Some(current_root);

        self.fill_source_poses(palette, bind_model);
        for (i, &pose) in self.source.iter().enumerate() {
            if let Some(&(id, binding)) = self.bindings.iter().find(|(_, b)| b.joint == i)
                && let Some(body) = world.get_row(id)
                && let Some((_, q, t)) = safe_decompose(pose)
            {
                let world_pos = origin + (root * (scale * t)).as_dvec3();
                if reset {
                    input.teleports.push((id, world_pos));
                }
                if body.tags.contains(EntityTags::KINEMATIC) {
                    input
                        .pose_targets
                        .push((id, world_pos, (root * q).normalize()));
                } else if body.tags.contains(EntityTags::DYNAMIC_BODY)
                    && let Some(link) = world.component::<JointLink>(id)
                    && let Some(parent) = world.component::<BoneCollider>(link.parent)
                    && parent.owner == owner
                    && parent.joint < self.source.len()
                    && let Some((_, parent_q, _)) = safe_decompose(self.source[parent.joint])
                {
                    input.drives.push(JointDrive {
                        child: id,
                        relative_rotation: canonical_quat(parent_q.inverse() * q),
                        stiffness: binding.stiffness,
                        damping: binding.damping,
                    });
                }
            }
        }
    }

    /// PostPhysics / EndPhysics phase: blends synced dynamic rigid-body transforms back into
    /// the displayed skin palette. On async frames, body world poses from Frame `N-1` are
    /// converted to actor-local space using `prev_submitted_root` so rapid character turns
    /// do not introduce 1-frame rotational drag onto dynamic limbs.
    pub fn blend_physics(
        &mut self,
        world: &World,
        skeleton: &SkeletonAsset,
        bind_model: &[Mat4],
        palette: &mut [Mat4],
        constraints: PoseConstraints<'_>,
    ) {
        let Some(owner) = self.bindings.first().map(|(_, b)| b.owner) else {
            return;
        };
        let Some(activity) = world.component::<AgentActivity>(owner) else {
            return;
        };
        if !activity.systems.physics {
            if !activity.systems.animation && self.previous.len() == palette.len() {
                palette.copy_from_slice(&self.previous);
            } else {
                self.previous.clear();
            }
            return;
        }
        let Some(row) = world.get_row(owner) else {
            return;
        };
        let origin = world.world_position(owner).unwrap();
        let root = row.transform.rot().normalize();
        let scale = row.transform.scl();
        if scale.abs().min_element() < 1e-6
            || skeleton.inverse_bind_matrices.len() != palette.len()
            || bind_model.len() != palette.len()
        {
            return;
        }
        let (phys_origin, phys_root, phys_scale) = if constraints.sync_step {
            (origin, root, scale)
        } else {
            self.prev_submitted_root.unwrap_or((origin, root, scale))
        };
        let phys_root_inv = phys_root.inverse();

        if self.source.len() != palette.len() {
            self.fill_source_poses(palette, bind_model);
        }
        if self.order.len() != skeleton.parents.len() {
            fill_topological_order(&skeleton.parents, &mut self.order);
        }
        self.displayed.resize(self.source.len(), Mat4::IDENTITY);
        self.parent_inv_cache.clear();
        self.parent_inv_cache.resize(self.source.len(), None);

        for &i in &self.order {
            let pose = self.source[i];
            let mut output = match skeleton.parents[i] {
                Some(parent) if (parent as usize) < self.source.len() => {
                    let p = parent as usize;
                    let src_inv =
                        *self.parent_inv_cache[p].get_or_insert_with(|| self.source[p].inverse());
                    self.displayed[p] * src_inv * pose
                }
                _ => pose,
            };
            if let Some(&(id, binding)) = self.bindings.iter().find(|(_, b)| b.joint == i)
                && let Some(body) = world.get_row(id)
                && body.tags.contains(EntityTags::DYNAMIC_BODY)
                && let Some((s, r, p)) = safe_decompose(output)
            {
                let linked = world
                    .component::<JointLink>(id)
                    .and_then(|link| world.component::<BoneCollider>(link.parent))
                    .is_some_and(|parent| {
                        parent.owner == owner && parent.joint < self.source.len()
                    });
                let local_p = (phys_root_inv
                    * (world.world_position(id).unwrap() - phys_origin).as_vec3())
                    / phys_scale;
                let mut local_q = (phys_root_inv * body.transform.rot()).normalize();
                if r.dot(local_q) < 0.0 {
                    local_q = -local_q;
                }
                let locked = constraints
                    .rig
                    .map_or(0., |rig| rig.lock_weight(i, constraints.contacts));
                let weight = if constraints.reset {
                    0.
                } else {
                    binding.weight.clamp(0., 1.) * (1. - locked)
                };
                output = Mat4::from_scale_rotation_translation(
                    s,
                    r.slerp(local_q, weight),
                    // Never blend last submission's world translation into
                    // this frame's connected limb. The current parent and
                    // bind offset define its pivot, even on a fast turn.
                    if linked { p } else { p.lerp(local_p, weight) },
                );
            }
            self.displayed[i] = output;
            palette[i] = output * skeleton.inverse_bind_matrices[i];
        }
        self.previous.clear();
        self.previous.extend_from_slice(palette);
    }
}
