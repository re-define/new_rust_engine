//! Parent-closed joint selection for presentation. Graph channels and the
//! published mesh palette keep their original indices across LOD changes.
use super::SkeletonBankBinding;
use crate::FullBodyRig;
use anyhow::{Result, ensure};
use engine_assets::SkeletonAsset;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(crate) struct JointPlan {
    pub generation: u64,
    pub query: Option<crate::DatabaseId>,
    pub joints: Box<[usize]>,
    pub channels: Box<[usize]>,
    /// Omitted joint to retained ancestor, sorted by joint for sparse history lookups.
    pub inherited: Box<[(usize, usize)]>,
    pub rig: Option<FullBodyRig>,
}

/// A mesh and its source clips need not use the same hierarchy or order.
/// Read both dependency sets once, when binding the asset.
#[derive(Clone, Debug, Default)]
pub(crate) struct BankDependencies {
    generation: u64,
    query: Option<crate::DatabaseId>,
    parents: Option<Arc<[Option<u16>]>>,
    live_query: Box<[usize]>,
}

impl BankDependencies {
    pub(super) fn new(bank: &super::MotionBank) -> Self {
        Self {
            generation: bank.graph.evaluation().generation(),
            query: bank.pose_query_generation(),
            parents: bank.bone_parents.as_deref().map(Arc::from),
            live_query: bank.pose_query_inputs(),
        }
    }

    fn close(&self, channels: &mut Vec<usize>) {
        channels.extend_from_slice(&self.live_query);
        if let Some(parents) = &self.parents {
            let mut needed = vec![false; parents.len()];
            for &i in channels.iter() {
                needed[i] = true;
            }
            crate::demand::close_parents(&mut needed, parents);
            channels.clear();
            channels.extend(
                needed
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &keep)| keep.then_some(i)),
            );
        } else {
            channels.sort_unstable();
            channels.dedup();
        }
    }
}

impl SkeletonBankBinding {
    /// Include every consumer of this binding: skin weights from all mesh
    /// parts, sockets and any gameplay transforms. IK and parent chains are
    /// added automatically. Omitted branches follow their nearest retained
    /// ancestor as rigid, bind-relative geometry. An empty request is invalid.
    pub fn with_required_joints(
        mut self,
        skeleton: &SkeletonAsset,
        required: impl IntoIterator<Item = usize>,
    ) -> Result<Self> {
        self.set_required_joints(skeleton, required)?;
        Ok(self)
    }

    /// Canonical dependency set for grouping independent owners of this
    /// skeleton. Compute only on a change to meshes, roles or rig data.
    pub fn required_joint_mask(
        &self,
        skeleton: &SkeletonAsset,
        required: impl IntoIterator<Item = usize>,
    ) -> Result<Vec<bool>> {
        let n = skeleton.joint_names.len();
        ensure!(
            self.joint_to_bank_bone.len() == n && skeleton.parents.len() == n,
            "joint demand belongs to a different skeleton"
        );
        let mut keep = vec![false; n];
        for j in required {
            ensure!(j < n, "joint {j} is outside the {n}-joint skeleton");
            keep[j] = true;
        }
        ensure!(keep.contains(&true), "empty joint demand");
        for j in self
            .hip_joint_idx
            .into_iter()
            .chain(self.ankles_left_right.into_iter().flatten())
        {
            keep[j] = true;
        }
        if let Some(rig) = &self.full_body {
            rig.require_joints(&mut keep);
        }
        for (j, &parent) in skeleton.parents.iter().enumerate().rev() {
            if let Some(parent) = parent {
                let p = usize::from(parent);
                ensure!(p < j, "joint {j} must follow its parent {p}");
                if keep[j] {
                    keep[p] = true;
                }
            } else {
                keep[j] = true;
            }
        }
        Ok(keep)
    }

    /// Recompile only when a consumer changes. The dense path needs no table.
    pub fn set_required_joints(
        &mut self,
        skeleton: &SkeletonAsset,
        required: impl IntoIterator<Item = usize>,
    ) -> Result<()> {
        let keep = self.required_joint_mask(skeleton, required)?;
        let n = keep.len();
        let dense = keep.iter().all(|&k| k);
        if self.lod.as_deref().map_or(dense, |plan| {
            plan.joints
                .iter()
                .copied()
                .eq(keep.iter().enumerate().filter_map(|(j, &k)| k.then_some(j)))
        }) {
            return Ok(());
        }
        if dense {
            self.lod = None;
            self.attribute_schema = Arc::new(crate::AttributeSchema::bake(
                &self.set_binding,
                &skeleton.joint_names,
                Some(&skeleton.parents),
                &[],
            ));
            self.rebuild_distant_lod(skeleton);
            return Ok(());
        }
        let plan = build_joint_plan(
            &keep,
            &skeleton.parents,
            &self.joint_to_bank_bone,
            &self.bank_dependencies,
            self.full_body.as_ref().map(|rig| rig.for_joints(&keep)),
        );
        let full: Vec<usize> = (0..n).collect();
        self.attribute_schema = Arc::new(crate::AttributeSchema::bake(
            &self.set_binding,
            &skeleton.joint_names,
            Some(&skeleton.parents),
            &[full.as_slice(), plan.joints.as_ref()],
        ));
        self.lod = Some(Arc::new(plan));
        self.rebuild_distant_lod(skeleton);
        Ok(())
    }

    /// Build a topology-driven distant skeletal LOD plan (`bone_lod >= 1`) that solves core
    /// silhouette joints (depth <= 2 + hip/roots) and rigidly inherits distal extremities
    /// (depth >= 3: hands, fingers, forearms, ankles/toes) while skipping sub-pixel far IK.
    pub(crate) fn rebuild_distant_lod(&mut self, skeleton: &SkeletonAsset) {
        let n = skeleton.joint_names.len();
        if n == 0 || skeleton.parents.len() != n || self.joint_to_bank_bone.len() != n {
            self.distant_lod = None;
            return;
        }
        let mut depth = vec![0u8; n];
        for (j, &parent) in skeleton.parents.iter().enumerate() {
            if let Some(p) = parent
                && (p as usize) < j
            {
                depth[j] = depth[p as usize].saturating_add(1);
            }
        }
        let mut keep = vec![false; n];
        for (j, &d) in depth.iter().enumerate() {
            if d <= 2 {
                keep[j] = true;
            }
        }
        if let Some(hip) = self.hip_joint_idx
            && hip < n
        {
            keep[hip] = true;
        }
        // Respect any narrower consumer-demanded `self.lod` mask as an upper bound.
        if let Some(req) = &self.lod {
            let mut req_mask = vec![false; n];
            for &j in req.joints.iter() {
                if j < n {
                    req_mask[j] = true;
                }
            }
            for j in 0..n {
                keep[j] &= req_mask[j];
            }
        }
        // Close parent chains so every retained joint has its full ancestry.
        for (j, &parent) in skeleton.parents.iter().enumerate().rev() {
            if let Some(p) = parent {
                let p = usize::from(p);
                if p < j && keep[j] {
                    keep[p] = true;
                }
            } else {
                keep[j] = true;
            }
        }
        if keep.iter().all(|&k| k) || !keep.iter().any(|&k| k) {
            self.distant_lod = None;
            return;
        }
        self.distant_lod = Some(Arc::new(build_joint_plan(
            &keep,
            &skeleton.parents,
            &self.joint_to_bank_bone,
            &self.bank_dependencies,
            None,
        )));
    }

    /// Share the same distant solve across different skin requirements on
    /// one rig. The near plan and its attribute layout remain owner-specific.
    pub fn reuse_distant_lod(&mut self, other: &Self) -> bool {
        let (Some(ours), Some(theirs)) = (&mut self.distant_lod, &other.distant_lod) else {
            return false;
        };
        if !Arc::ptr_eq(&self.set_binding, &other.set_binding)
            || ours.joints != theirs.joints
            || ours.channels != theirs.channels
            || ours.inherited != theirs.inherited
        {
            return false;
        }
        ours.clone_from(theirs);
        true
    }

    /// Mesh-space indices in FK order. None denotes a dense binding.
    pub fn required_joints(&self) -> Option<&[usize]> {
        self.lod.as_ref().map(|plan| plan.joints.as_ref())
    }

    /// Distal-pruned core silhouette joint indices solved for distant reduced-rate actors.
    pub fn distant_lod_joints(&self) -> Option<&[usize]> {
        self.distant_lod.as_ref().map(|plan| plan.joints.as_ref())
    }
}

fn build_joint_plan(
    keep: &[bool],
    parents: &[Option<u16>],
    joint_to_bank_bone: &[Option<u16>],
    bank: &BankDependencies,
    rig: Option<FullBodyRig>,
) -> JointPlan {
    let mut joints = Vec::new();
    let mut inherited = Vec::new();
    let mut channels = Vec::new();
    let mut source = vec![0usize; keep.len()];
    for (j, &needed) in keep.iter().enumerate() {
        if needed {
            joints.push(j);
            source[j] = j;
            if let Some(channel) = joint_to_bank_bone[j] {
                channels.push(usize::from(channel));
            }
        } else {
            let p = usize::from(parents[j].expect("all roots retained"));
            source[j] = source[p];
            inherited.push((j, source[j]));
        }
    }
    bank.close(&mut channels);
    JointPlan {
        generation: bank.generation,
        query: bank.query,
        joints: joints.into(),
        channels: channels.into(),
        inherited: inherited.into(),
        rig,
    }
}
