//! One display plan per job. The VM owns which local channels it can recover
//! at each endpoint. The palette owns which joints have actually been solved.
use super::*;
use crate::MotionBank;

impl PoseCadence {
    fn same_binding(&self, binding: &SkeletonBankBinding) -> bool {
        std::ptr::eq(self.binding.as_ptr(), Arc::as_ptr(&binding.set_binding))
    }

    fn bind(&mut self, binding: &SkeletonBankBinding, plan: Option<&Arc<JointPlan>>) {
        // Keep only the binding's identity. Narrowing its joint mask leaves
        // this identity intact, replacing the rig or the bank does not.
        if !self.same_binding(binding) {
            self.binding = Arc::downgrade(&binding.set_binding);
        }
        match (&self.plan, plan) {
            (None, None) => {}
            (Some(old), Some(next)) if Arc::ptr_eq(old, next) => {}
            _ => self.plan = plan.cloned(),
        }
    }
}

impl<'a> PoseJob<'a> {
    // An estimate for scheduling. History, rebinds and simulation can still
    // promote the actor independently before the VM runs.
    pub(super) fn requested_plan(&self) -> Option<&'a Arc<JointPlan>> {
        if self.force_full_skeleton {
            None
        } else if self.bone_lod > 0 {
            self.binding
                .distant_lod
                .as_ref()
                .or(self.binding.lod.as_ref())
        } else {
            self.binding.lod.as_ref()
        }
    }
}

impl PoseWorker {
    fn restore(&mut self, bank: &MotionBank, inst: &mut UafInstance) {
        if !self.vm.restore_pose_endpoints(bank, inst) {
            inst.retire_deferred_pose();
            inst.cadence.invalidate();
            inst.cadence.full_on_resume = true;
        }
    }

    pub(super) fn prepare_demand<'a>(
        &mut self,
        task: &mut PoseJob<'a>,
    ) -> Option<&'a Arc<JointPlan>> {
        let plan = task.requested_plan();
        let inst = &mut *task.instance;
        let bank = task.ctx.bank;
        let binding = task.binding;
        inst.check_pose_generation(bank);
        let plan = plan.filter(|_| {
            inst.history.scope() != crate::HistoryScope::Full && !inst.cadence.full_on_resume
        });
        // Switching authority can precede the first admitted simulation step.
        // A zero-step display must also be able to use both endpoints in full.
        let vm_plan = if inst.simulation().is_some()
            || (inst.cadence.steady_valid && inst.cadence.last_mirrored != inst.mirrored)
        {
            None
        } else {
            plan
        };
        if inst.pose_demand_changed(vm_plan) {
            self.restore(bank, inst);
        }
        let plan = if inst.cadence.full_on_resume {
            None
        } else {
            plan
        };
        inst.cadence.bind(binding, plan);
        plan
    }
}

impl UafInstance {
    fn check_pose_generation(&mut self, bank: &MotionBank) {
        if self
            .graph_generation()
            .is_some_and(|id| id != bank.graph.evaluation().generation())
        {
            self.cadence.invalidate();
            self.cadence.full_on_resume = true;
        }
    }

    pub(crate) fn prepare_fixed_pose(&mut self, bank: &MotionBank) {
        if self.pose_demand_changed(None) {
            WORKER.with_borrow_mut(|worker| worker.restore(bank, self));
        }
    }

    /// A sleeping actor can acquire a new mesh or a deep socket. Demand
    /// changes must not advance clocks, emit notifications or repeat IK.
    pub fn needs_display_refresh(&self, binding: &SkeletonBankBinding) -> bool {
        self.needs_display_refresh_for(binding, false)
    }

    pub fn needs_display_refresh_for(
        &self,
        binding: &SkeletonBankBinding,
        force_full: bool,
    ) -> bool {
        !self.palette.is_empty()
            && (!self.cadence.same_binding(binding)
                || self.cadence.plan.as_ref().is_some_and(|old| {
                    // Rechecking someone else's socket is not a request to
                    // promote every sleeping actor sharing this distant plan.
                    if force_full {
                        return true;
                    }
                    if binding
                        .distant_lod
                        .as_ref()
                        .is_some_and(|far| Arc::ptr_eq(far, old))
                    {
                        return false;
                    }
                    binding.required_joints().is_none_or(|next| {
                        next.iter().any(|j| old.joints.binary_search(j).is_err())
                    })
                }))
    }

    /// Fill omitted joints at the frozen display time. A retained parent can
    /// carry IK or physical corrections, so keep its displayed transform.
    pub fn complete_display(
        &mut self,
        skeleton: &SkeletonAsset,
        binding: &SkeletonBankBinding,
        bank: &MotionBank,
    ) {
        let count = skeleton.joint_names.len();
        if self.palette.is_empty() || binding.joint_to_bank_bone.len() != count {
            return;
        }
        let same_rig = self.palette.len() == count && self.cadence.same_binding(binding);
        self.check_pose_generation(bank);
        if same_rig && self.cadence.plan.is_none() && !self.cadence.full_on_resume {
            return;
        }
        let old = self.cadence.plan.take();
        self.cadence.bind(binding, None);
        self.palette.resize(count, Mat4::IDENTITY);
        WORKER.with_borrow_mut(|worker| {
            if self.pose_demand_changed(None) {
                worker.restore(bank, self);
            }
            if self.cadence.full_on_resume {
                self.palette.fill(Mat4::IDENTITY);
                self.solved_joints = 0;
                return;
            }
            let pose = display_pose(
                &mut worker.blended,
                &self.prev_pose,
                &self.current_pose,
                self.cadence.alpha,
                None,
            );
            let global = &mut worker.model;
            global.resize(count, Mat4::IDENTITY);
            if let Some(old) = old.filter(|_| same_rig) {
                for &j in &old.joints {
                    global[j] = self.palette[j] * binding.bind_model[j];
                }
                for &(j, _) in &old.inherited {
                    let local = local_matrix(skeleton, binding, pose, j);
                    global[j] = match skeleton.parents[j] {
                        Some(p) if (p as usize) < j => global[p as usize] * local,
                        _ => local,
                    };
                    self.palette[j] = global[j] * skeleton.inverse_bind_matrices[j];
                }
            } else {
                // A different rig may have the same joint count but a different
                // channel mapping or hierarchy. None of its matrices are reusable.
                forward_kinematics(skeleton, binding, pose, global, None);
                skin_palette(skeleton, global, &mut self.palette, None);
            }
            self.solved_joints = count;
        });
    }
}
