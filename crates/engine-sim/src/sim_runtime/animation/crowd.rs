//! UE6 `UAFMass`-modeled distant crowd phase-bucket deduplication.
//!
//! Distant `> 56 m` reduced-cadence (`<= 30 Hz`) silhouette actors without sockets,
//! physical bones, warp targets, simulation graphs, modules, or upper-body overlays
//! share one FK evaluation per `(skeleton, clip_range, 1-frame displayed phase, mirrored)`
//! key and alias the bucket leader's `SkinMatrices` slice in `frame.skins`.

use super::{ActorInput, PosePublication, RigBinding};
use engine_core::{AssetId, EntityId};
use engine_uaf::UafInstance;
use glam::DVec3;
use std::collections::HashMap;

const CROWD_ALIAS_MIN_DIST_SQ: f64 = 56.0 * 56.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::sim_runtime) struct CrowdBucketKey {
    skeleton: AssetId,
    clip_start: u32,
    clip_end: u32,
    phase_bucket: u16,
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
        let dt = self.dt.max(0.0);
        let frame_rate = rig.bank.fps * uaf.playback_speed.clamp(0.45, 1.85);
        // Key by the actual frame this actor will display at the end of the step at
        // half-frame granularity (max ±0.25 frame / ~2 mm vertical hip error vs leader)
        // so distant crowd deduplication never introduces visible vertical snapping.
        let disp_offset_s = uaf.projected_display_offset_s(dt, input.interval);
        let target_rel = (rel as f32 + uaf.sample_fraction + disp_offset_s * frame_rate)
            .rem_euclid(clip_len as f32);
        let sub_slots = clip_len.saturating_mul(2).max(1);
        let phase_bucket = ((target_rel * 2.0).round() as usize % sub_slots) as u16;
        let bucket_key = CrowdBucketKey {
            skeleton: input.skeleton,
            clip_start: range.start as u32,
            clip_end: range.end as u32,
            phase_bucket,
            mirrored: uaf.mirrored,
        };
        if let Some(&(leader_idx, leader_entity)) = self.leaders.get(&bucket_key) {
            // Advance scalar playback clock smoothly and invalidate cadence interpolation
            // so exiting aliasing (approaching < 56 m or becoming a bucket leader) evaluates
            // cleanly at `alpha = 1.0` instead of interpolating from a stale pre-alias `prev_pose`.
            let adv = uaf.sample_fraction + dt * frame_rate;
            let next_rel = (rel + adv.floor() as usize) % clip_len;
            uaf.current_sample = range.start + next_rel;
            uaf.sample_fraction = adv.fract();
            uaf.clip_time_s += dt;
            uaf.invalidate_cadence();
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine_assets::SkeletonAsset;
    use engine_uaf::{MotionBank, SkeletonBankBinding};
    use glam::{Mat4, Quat};
    use std::sync::Arc;

    fn make_rig(frames: usize) -> RigBinding {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        for _ in 0..frames {
            for v in [0.0f32; 28] {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            for v in Quat::IDENTITY.to_array() {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        std::fs::write(dir.path().join("poses.bin"), bytes).unwrap();
        std::fs::write(
            dir.path().join("bank.json"),
            serde_json::json!({
                "version": 1,
                "fps": 30,
                "bones": ["pelvis"],
                "clips": [{"name": "walk_01", "frames": frames, "looped": true}]
            })
            .to_string(),
        )
        .unwrap();
        let bank = Arc::new(MotionBank::load_from_dir(dir.path()).unwrap());
        let skeleton = Arc::new(SkeletonAsset {
            name: "crowd_test".into(),
            joint_names: vec!["pelvis".into()],
            parents: vec![None],
            inverse_bind_matrices: vec![Mat4::IDENTITY],
            bind_local_transforms: vec![Mat4::IDENTITY],
        });
        let binding = SkeletonBankBinding::build(&skeleton, &bank);
        RigBinding {
            skeleton,
            bank,
            binding,
        }
    }

    fn distant_input(index: usize, skeleton: AssetId) -> ActorInput {
        ActorInput {
            index,
            position: DVec3::new(0.0, 0.0, 72.0),
            rotation: Quat::IDENTITY,
            mesh_rotation: Quat::IDENTITY,
            clip: None,
            cold: false,
            mover_active: true,
            skeleton,
            prediction: Default::default(),
            physics: Default::default(),
            targets: 0..0,
            interval: 1.0 / 30.0,
            reset: false,
        }
    }

    #[test]
    fn crowd_aliaser_separates_opposite_stride_phases_and_invalidates_aliased_cadence() {
        let rig = make_rig(192);
        let skel_id = AssetId::from_path("crowd_test");
        let mut leaders = HashMap::new();
        let mut aliases = Vec::new();
        let mut publication = PosePublication::default();
        let mut aliaser = CrowdAliaser {
            camera_pos: DVec3::ZERO,
            dt: 1.0 / 60.0,
            leaders: &mut leaders,
            aliases: &mut aliases,
            publication: &mut publication,
        };

        let make_uaf = |id: u32, sample: usize, frac: f32| {
            let mut u = UafInstance::new(EntityId::new(id, 1), 1, 0.0, false);
            u.palette.push(Mat4::IDENTITY);
            u.desired_clip_range = Some(0..192);
            u.current_sample = sample;
            u.sample_fraction = frac;
            u
        };

        let mut leader = make_uaf(1, 10, 0.0);
        let mut opposite_phase = make_uaf(2, 16, 0.0); // 6 frames later = opposite bounce peak!
        let mut matched_phase = make_uaf(3, 10, 0.1);

        assert!(!aliaser.try_alias(&distant_input(0, skel_id), leader.entity, &rig, &mut leader));
        // Previously 16 coarse buckets (12 frames wide) aliased frame 10 and frame 16 together,
        // causing 3.2 cm vertical hip teleports. Half-frame bucketing must keep them distinct.
        assert!(!aliaser.try_alias(
            &distant_input(1, skel_id),
            opposite_phase.entity,
            &rig,
            &mut opposite_phase
        ));
        assert!(aliaser.try_alias(
            &distant_input(2, skel_id),
            matched_phase.entity,
            &rig,
            &mut matched_phase
        ));
        assert_eq!(aliases, vec![(2, matched_phase.entity, 0)]);
        assert_eq!(matched_phase.cadence_interval(), 0.0);
        assert_eq!(matched_phase.display_age_s(), 0.0);
    }
}
