//! Explicit, actor-local reads of channels omitted by a presentation solve.
//! Requests materialize both endpoints without touching the display palette.
use super::EvaluationVm;
use crate::{BoneDemand, CompactPose, MotionBank, PoseView, UafInstance, demand::close_parents};
use anyhow::{Result, ensure};

impl UafInstance {
    fn check_pose_source(&self, bank: &MotionBank) -> Result<()> {
        let generation = bank.graph.evaluation().generation();
        ensure!(
            self.program.pose_graph == generation && self.graph_generation() == Some(generation),
            "UAF {:?} has no published pose for graph {generation} (updated {:?}, evaluated {})",
            self.entity,
            self.graph_generation(),
            self.program.pose_graph
        );
        let n = bank.bone_names.len();
        ensure!(
            self.current_pose.rotations.len() == n && self.prev_pose.rotations.len() == n,
            "UAF {:?} has incompatible pose endpoints for {n} channels",
            self.entity
        );
        Ok(())
    }

    /// Read local rotations by **motion bank** index. Duplicate indices and
    /// repeated calls are harmless. A failed request leaves both poses intact.
    /// Additional channels remain readable until the next actual solve.
    pub fn request_pose(&mut self, bank: &MotionBank, channels: &[usize]) -> Result<PoseView<'_>> {
        self.check_pose_source(bank)?;
        let n = bank.bone_names.len();
        for &i in channels {
            ensure!(
                i < n,
                "motion bank channel {i} is outside the {n}-channel pose"
            );
        }
        let Some(deferred) = self.program.deferred.as_mut() else {
            return Ok(self.current_pose());
        };
        if channels
            .iter()
            .all(|i| deferred.valid().binary_search(i).is_ok())
        {
            return Ok(self.current_pose());
        }
        // Size by the validated bank, not by an untrusted list of requests.
        let mut required = vec![false; n];
        for &i in channels {
            required[i] = true;
        }
        if let Some(parents) = &bank.bone_parents {
            close_parents(&mut required, parents);
        }
        let sources: Vec<_> = required
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| v.then_some(i))
            .collect();
        let demand = BoneDemand::sparse(&sources);
        let mut vm = EvaluationVm::default();
        vm.recover_rotations(bank, &deferred.previous, &mut self.prev_pose, demand);
        vm.recover_rotations(bank, &deferred.current, &mut self.current_pose, demand);

        for &i in deferred.valid() {
            required[i] = true;
        }
        if required.iter().all(|&v| v) {
            self.program.deferred = None;
        } else {
            deferred.expanded.clear();
            deferred.expanded.extend(
                required
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &v)| v.then_some(i)),
            );
        }
        Ok(self.current_pose())
    }

    /// Require a complete current pose. The previous pose also becomes fully
    /// readable. This does not run Update, dispatch events or advance playback.
    pub fn request_full_pose(&mut self, bank: &MotionBank) -> Result<&CompactPose> {
        self.check_pose_source(bank)?;
        ensure!(
            self.ensure_full_pose(bank),
            "UAF pose recipe belongs to a retired graph"
        );
        Ok(&self.current_pose)
    }
}
