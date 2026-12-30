//! UE6 `UAFMass`-modeled distant crowd phase-bucket deduplication.
//!
//! Distant `> 56 m` reduced-cadence (`<= 30 Hz`) silhouette actors without sockets,
//! physical bones, warp targets, simulation graphs, modules, or upper-body overlays
//! share one FK evaluation per `(skeleton, clip_range, 16-bucket quantized phase, mirrored)`
//! key and alias the bucket leader's `SkinMatrices` slice in `frame.skins`.

use super::{ActorInput, PosePublication, RigBinding};
use engine_core::{AssetId, EntityId};
use engine_uaf::UafInstance;
use glam::DVec3;
use std::collections::HashMap;

const CROWD_PHASE_BUCKETS: u8 = 16;
const CROWD_ALIAS_MIN_DIST_SQ: f64 = 56.0 * 56.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::sim_runtime) struct CrowdBucketKey {
    skeleton: AssetId,
    clip_start: u32,
    clip_end: u32,
    phase_bucket: u8,
    mirrored: bool,
}

pub(super) struct CrowdAliaser<'a> {
    pub(super) camera_pos: DVec3,
    pub(super) dt: f32,
    pub(super) leaders: &'a mut HashMap<CrowdBucketKey, (usize, EntityId)>,
    pub(super) aliases: &'a mut Vec<(usize, EntityId, usize)>,
    pub(super) publication: &'a mut PosePublication,
}

impl CrowdAliaser<'_> {
    pub(super) fn try_alias(
        &mut self,
        input: &ActorInput,
        entity: EntityId,
        rig: &RigBinding,
        uaf: &mut UafInstance,
    ) -> bool {
        let can_alias = input.interval >= 1.0 / 31.0
            && self.camera_pos.distance_squared(input.position) > CROWD_ALIAS_MIN_DIST_SQ
            && input.targets.is_empty()
            && uaf.simulation().is_none()
            && !uaf.upper_body_overlay
            && !uaf.palette.is_empty()
            && uaf.palette.len() == rig.skeleton.joint_names.len();
        if !can_alias {
            return false;
        }
        let Some(range) = uaf.desired_clip_range.as_ref().filter(|r| !r.is_empty()) else {
            return false;
        };
        let clip_len = range.len().max(1);
        let rel = uaf.current_sample.saturating_sub(range.start) % clip_len;
        let frac = ((rel as f32 + uaf.sample_fraction) / clip_len as f32).fract();
        let phase_bucket = ((frac.clamp(0.0, 0.9999) * f32::from(CROWD_PHASE_BUCKETS)) as u8)
            % CROWD_PHASE_BUCKETS;
        let bucket_key = CrowdBucketKey {
            skeleton: input.skeleton,
            clip_start: range.start as u32,
            clip_end: range.end as u32,
            phase_bucket,
            mirrored: uaf.mirrored,
        };
        if let Some(&(leader_idx, leader_entity)) = self.leaders.get(&bucket_key) {
            // Advance scalar playback clock lightly so phase walks smoothly across buckets.
            let adv = uaf.sample_fraction
                + self.dt.max(0.0) * rig.bank.fps * uaf.playback_speed.clamp(0.45, 1.85);
            let next_rel = (rel + adv.floor() as usize) % clip_len;
            uaf.current_sample = range.start + next_rel;
            uaf.sample_fraction = adv.fract();
            uaf.clip_time_s += self.dt.max(0.0);
            if let Some(&leader_prev) = self.publication.previous.get(&leader_entity) {
                self.publication.previous.insert(entity, leader_prev);
            } else if let Some(&slice) = self.publication.current.get(&entity) {
                self.publication.previous.insert(entity, slice);
            }
            self.aliases.push((input.index, entity, leader_idx));
            return true;
        }
        self.leaders.insert(bucket_key, (input.index, entity));
        false
    }
}
