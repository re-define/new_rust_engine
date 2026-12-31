//! Read-only local poses. Sparse endpoints keep full-sized backing storage,
//! but only the evaluated bank channels are valid rotations.

use super::{CompactPose, UafInstance};
use crate::{BoneDemand, Channel, ChannelType};
use glam::{Quat, Vec3};

/// A borrowed endpoint of the actor's last local pose evaluation.
/// Reading it never advances animation or materializes missing rotations.
#[derive(Clone, Copy)]
pub struct PoseView<'a> {
    pose: &'a CompactPose,
    demand: BoneDemand<'a>,
}

impl<'a> PoseView<'a> {
    /// Hip translation remains available at every skeletal LOD.
    pub fn hip(self) -> Vec3 {
        self.pose.hip
    }

    /// Local rotation by motion-bank channel. An omitted or out-of-range
    /// channel returns `None`, distinct from an evaluated identity rotation.
    pub fn rotation(self, bank_index: usize) -> Option<Quat> {
        if !self.demand.contains(bank_index) {
            return None;
        }
        self.pose.rotations.get(bank_index).copied()
    }

    /// Typed values are independent of rotation LOD. A handle from another
    /// graph generation cannot read this endpoint's values.
    pub fn channel<T: ChannelType>(self, channel: Channel<T>) -> Option<T> {
        channel.get(self.pose)
    }

    /// All local rotations in bank order, only when the endpoint is dense.
    pub fn full_rotations(self) -> Option<&'a [Quat]> {
        self.demand
            .channels()
            .is_none()
            .then_some(self.pose.rotations.as_slice())
    }
}

impl UafInstance {
    /// Current local pose before display interpolation and skinning.
    pub fn current_pose(&self) -> PoseView<'_> {
        self.pose_view(&self.current_pose)
    }

    /// Previous local endpoint. Its time can span multiple display frames.
    pub fn previous_pose(&self) -> PoseView<'_> {
        self.pose_view(&self.prev_pose)
    }

    fn pose_view<'a>(&'a self, pose: &'a CompactPose) -> PoseView<'a> {
        PoseView {
            pose,
            demand: self
                .evaluated_channels()
                .map_or_else(BoneDemand::default, BoneDemand::sparse),
        }
    }
}
