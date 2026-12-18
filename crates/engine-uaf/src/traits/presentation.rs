//! Pose cadence, worker-local scratch and publication of display-space skin matrices.
use super::{CompactPose, TraitStack, UafEvalContext, UafInstance};
use crate::{AnimState, PoseStage, SkeletonBankBinding, program::EvaluationVm};
use engine_assets::SkeletonAsset;
use engine_core::motion::RootMotionDelta;
use engine_jobs::WorkerPool;
use glam::Mat4;
use std::cell::RefCell;

/// Bake a pose without contact constraints, reusing the caller's model-space scratch.
pub fn bake_skin_matrices_bound(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    global_scratch: &mut [Mat4],
    out: &mut [Mat4],
) {
    let n = skeleton
        .joint_names
        .len()
        .min(out.len())
        .min(global_scratch.len());
    let model = &mut global_scratch[..n];
    forward_kinematics(skeleton, binding, pose, model);
    skin_palette(skeleton, model, out);
}

fn forward_kinematics(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    global_scratch: &mut [Mat4],
) {
    let hip_j = binding.hip_joint_idx;
    for j in 0..global_scratch.len() {
        let bind_local = skeleton.bind_local_transforms[j];
        let local = if let Some(b_idx) = binding.joint_to_bank_bone.get(j).copied().flatten()
            && let Some(&anim_q) = pose.rotations.get(b_idx as usize)
        {
            let (mut s, mut t) = binding.bind_trs[j];
            if let Some((offset, scale)) = pose.values.transform(b_idx as usize) {
                s *= scale;
                t += offset;
            }
            if hip_j == Some(j) {
                // Use the rig's own hip height for long vertical offsets (slides and climbs).
                // A constant 25 cm limit left low poses visibly floating above the ground.
                t += pose.hip.clamp_length_max(t.length().max(0.35));
            }
            Mat4::from_scale_rotation_translation(s, anim_q, t)
        } else {
            bind_local
        };
        global_scratch[j] = match skeleton.parents[j] {
            Some(p) if (p as usize) < j => global_scratch[p as usize] * local,
            _ => local,
        };
    }
}

fn skin_palette(skeleton: &SkeletonAsset, model: &[Mat4], out: &mut [Mat4]) {
    for ((matrix, global), inverse) in out
        .iter_mut()
        .zip(model)
        .zip(&skeleton.inverse_bind_matrices)
    {
        *matrix = *global * *inverse;
    }
}

/// Pose updates can run at a lower frequency than presentation. Keep the real
/// elapsed time and distribute the first deadline across the crowd.
#[derive(Default, Clone, Debug)]
pub(super) struct PoseCadence {
    pub(super) interval: f32,
    elapsed: f32,
    until_next: f32,
    warm: bool,
}

impl PoseCadence {
    pub(super) fn tick(
        &mut self,
        dt: f32,
        interval: f32,
        id: u32,
        force: bool,
    ) -> (Option<f32>, f32) {
        self.elapsed += dt;
        self.until_next -= dt;
        let reset = force || interval != self.interval;
        self.interval = interval;
        if reset || interval <= dt || self.until_next <= 0.0 {
            let delta = std::mem::take(&mut self.elapsed);
            self.until_next = if reset {
                interval * (0.5 + 0.5 * (id.wrapping_mul(2654435761) >> 16) as f32 / 65536.)
            } else {
                (self.until_next + interval).max(0.0)
            };
            self.warm = !reset && interval > dt;
            (Some(delta), if self.warm { 0. } else { 1. })
        } else {
            (
                None,
                if self.warm {
                    (self.elapsed / interval).clamp(0., 1.)
                } else {
                    1.
                },
            )
        }
    }
}

pub struct PoseJob<'a> {
    pub ctx: UafEvalContext<'a>,
    pub instance: &'a mut UafInstance,
    pub skeleton: &'a SkeletonAsset,
    pub binding: &'a SkeletonBankBinding,
    pub stack: &'a TraitStack,
    pub interval: f32,
    pub reset: bool,
}

struct PoseWorker {
    model: Vec<Mat4>,
    blended: CompactPose,
    vm: EvaluationVm,
}

thread_local! {
    static WORKER: RefCell<PoseWorker> = RefCell::new(PoseWorker {
        model: Vec::new(),
        blended: CompactPose::identity(0),
        vm: EvaluationVm::default(),
    });
}

pub(super) fn evaluate(
    stack: &TraitStack,
    ctx: &UafEvalContext,
    inst: &mut UafInstance,
) -> RootMotionDelta {
    WORKER.with_borrow_mut(|worker| worker.vm.evaluate(stack, ctx, inst))
}

/// Run disjoint pose jobs with reusable scratch per worker. Pose interpolation is
/// in joint space before forward kinematics so rotations remain orthonormal.
pub fn evaluate_pose_jobs(pool: &WorkerPool, jobs: &mut [PoseJob<'_>]) -> usize {
    let grain = jobs.len().div_ceil(pool.total_slots() * 2).max(4);
    pool.count_chunks_mut(jobs, grain, |batch| {
        WORKER.with_borrow_mut(|worker| {
            batch
                .iter_mut()
                .map(|job| usize::from(worker.run(job)))
                .sum()
        })
    })
}

impl PoseWorker {
    /// Returns whether this frame required a new evaluated pose.
    fn run(&mut self, task: &mut PoseJob<'_>) -> bool {
        let inst = &mut *task.instance;
        let count = task.skeleton.joint_names.len();
        let resized = inst.palette.len() != count;
        if resized {
            inst.history.clear();
        }
        if resized || task.reset {
            inst.foot_lock_world = [None; 2];
            inst.foot_lock_blend = [0.; 2];
        }
        let graph = task.ctx.bank.graph.evaluation();
        let stage = graph.history;
        inst.history.prepare(
            stage,
            graph.history_scope(task.ctx.bank.kd_tree.is_some()),
            task.binding,
            count,
        );
        let was_hit = inst.graph.hit_weight > 0.;
        let changed = task.stack.update(&task.ctx, inst);
        // A one-shot refresh must not change the configured interval:
        // otherwise returning to it would force a second refresh next tick.
        // A throttled actor must also publish the first neutral frame after a hit.
        let active_blend = inst.graph.transition_weight(task.ctx.bank) < 1.
            || was_hit
            || inst.graph.hit_weight > 0.
            || inst.graph.state == AnimState::Land;
        let (step, alpha) = inst.cadence.tick(
            task.ctx.dt,
            task.interval,
            inst.entity.index,
            changed || active_blend || task.reset || resized,
        );
        if let Some(delta) = step {
            let eval = UafEvalContext {
                dt: delta,
                ..task.ctx
            };
            self.vm.evaluate(task.stack, &eval, inst);
        }
        let blended = &mut self.blended;
        let pose = if alpha >= 1.0 {
            &inst.current_pose
        } else {
            blended.hip = inst.prev_pose.hip.lerp(inst.current_pose.hip, alpha);
            blended.values.clone_from(&inst.current_pose.values);
            blended
                .values
                .interpolate(&inst.prev_pose.values, alpha, None, false);
            blended.rotations.clear();
            blended.rotations.extend(
                inst.prev_pose
                    .rotations
                    .iter()
                    .zip(&inst.current_pose.rotations)
                    .map(|(from, to)| from.lerp(*to, alpha)),
            );
            &*blended
        };
        let global = &mut self.model;
        global.resize(count, Mat4::IDENTITY);
        inst.palette.resize(count, Mat4::IDENTITY);
        forward_kinematics(task.skeleton, task.binding, pose, global);
        let mount = task.ctx.world_rot.inverse() * task.ctx.mesh_to_world;
        if stage == PoseStage::Evaluated {
            inst.history.record(task.ctx.dt, mount, global);
        }
        let gates = pose.values.contact_weights();
        inst.contacts = match (&task.ctx.physics.traversal, &task.binding.full_body) {
            (Some(action), Some(rig)) => {
                let weights = task.ctx.bank.graph.contact_weights(action);
                rig.solve(
                    global,
                    action,
                    std::array::from_fn(|i| weights[i] * gates[i]),
                )
            }
            (None, Some(rig)) if inst.foot_lock_blend != [0.; 2] => {
                rig.plant_feet(
                    global,
                    task.ctx.world_pos,
                    task.ctx.mesh_to_world,
                    task.ctx.world_rot * glam::Vec3::Z,
                    &mut inst.foot_lock_world,
                    std::array::from_fn(|i| inst.foot_lock_blend[i] * gates[i + 2]),
                );
                Default::default()
            }
            _ => Default::default(),
        };
        if stage != PoseStage::Evaluated {
            inst.history.record(task.ctx.dt, mount, global);
        }
        skin_palette(task.skeleton, global, &mut inst.palette);
        step.is_some()
    }
}
