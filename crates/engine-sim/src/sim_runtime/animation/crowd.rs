//! Only distant, reduced-cadence displays may share final skin matrices.
//! The graph, clock and event stream remain owned by each actor.

use super::*;

// This visual error floor is independent of the scene's throttling radius.
// Lowering reduced_rate_m alone must not enable sharing for close-up actors.
const CROWD_ALIAS_MIN_DIST_SQ: f64 = 56.0 * 56.0;

pub(super) fn candidate(job: &PoseJob<'_>, camera: DVec3) -> bool {
    job.interval >= 1.0 / 31.0
        && camera.distance_squared(job.ctx.world_pos) > CROWD_ALIAS_MIN_DIST_SQ
        && !job.reset
        && !job.force_full_skeleton
        && job.ctx.warp_targets.is_empty()
        && job.instance.simulation().is_none()
        && !job.instance.upper_body_overlay
        && job.instance.desired_clip_range.is_some()
}

pub(super) fn evaluate(
    pool: &WorkerPool,
    jobs: &mut [PoseJob<'_>],
    candidates: &[(usize, EntityId)],
    aliases: &mut Vec<(usize, EntityId, usize)>,
    publication: &mut PosePublication,
    skin_matrices: &mut Vec<Mat4>,
) -> usize {
    PoseJob::evaluate_crowd(pool, jobs, |index, job, leader| {
        let (slot, entity) = candidates[index];
        if let Some(first) = leader {
            let (leader_slot, leader_entity) = candidates[first];
            aliases.push((slot, entity, leader_slot));
            // Moving between buckets must not substitute another actor's
            // previous pose. Only deduplicate a previously shared slice.
            if publication.current.get(&entity) == publication.current.get(&leader_entity)
                && let Some(&previous) = publication.previous.get(&leader_entity)
            {
                publication.previous.insert(entity, previous);
                return;
            }
        }
        record_previous_palette(
            publication,
            entity,
            Some(&job.instance.palette),
            false,
            skin_matrices,
        );
    })
}
