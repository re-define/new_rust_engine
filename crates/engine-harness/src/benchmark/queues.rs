//! Validate retired GPU work for reproducible benchmark routes.
use super::stats::RenderAccum;
use anyhow::{Result, ensure};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QueueCheck {
    /// Normal load must not trigger queue recovery or drop work.
    Standard,
    /// Also prove that the route exercised cached shadows and voxel casters.
    Vsm,
}

impl QueueCheck {
    pub(super) fn verify(self, stats: &RenderAccum) -> Result<()> {
        ensure!(
            stats.sum_instances > 0
                && (stats.sum_eff_tris_main > 0
                    || stats.indexed_main > 0
                    || stats.sum_voxel_bricks > 0),
            "no rendered geometry in measured benchmark frames"
        );
        ensure!(
            stats.dag_overflow_frames == 0,
            "DAG traversal overflowed in {} frames (worst {})",
            stats.dag_overflow_frames,
            stats.dag_worst_overflow
        );
        ensure!(
            stats.overflow_frames == 0 && stats.shadow_drops == [0; 4],
            "shadow queues retried in {} frames, dropped {:?}",
            stats.overflow_frames,
            stats.shadow_drops
        );
        ensure!(
            stats.ray_dyn_dropped == 0,
            "dropped {} dynamic ray instances",
            stats.ray_dyn_dropped
        );
        if self == Self::Vsm {
            ensure!(
                stats.sum_vsm_req > 0
                    && stats.sum_vsm_hits > 0
                    && stats.sum_vsm_dirty > 0
                    && stats.sum_shadow_bricks > 0,
                "missing VSM work: {} page requests, {} hits, {} updates, {} shadow bricks",
                stats.sum_vsm_req,
                stats.sum_vsm_hits,
                stats.sum_vsm_dirty,
                stats.sum_shadow_bricks
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_runtime::RenderThreadMetrics;

    #[test]
    fn later_success_cannot_hide_earlier_queue_loss() -> Result<()> {
        for issue in ["traversal", "retry", "drop", "instances"] {
            let mut first = RenderThreadMetrics::default();
            let stream = &mut first.gpu_stream;
            stream.gpu_scene_instances = 4;
            stream.effective_cluster_tris_main = 64;
            let clean = first.clone();
            match issue {
                "traversal" => first.gpu_stream.traversal.overflow = 1,
                "retry" => first.gpu_stream.shadow_retried = true,
                "drop" => first.gpu_stream.shadow_jobs_dropped[3] = 1,
                _ => first.gpu_stream.ray_dyn_instances[2] = 1,
            }
            let mut stats = RenderAccum::default();
            stats.record(&first, 0, 0, false, &mut None)?;
            let mut next = clean;
            next.frame_id = 1;
            next.gpu_memory.frame_id = 1;
            stats.record(&next, 0, 1, false, &mut None)?;
            assert!(QueueCheck::Standard.verify(&stats).is_err(), "{issue}");
        }
        Ok(())
    }

    #[test]
    fn vsm_requires_both_cache_reuse_and_voxel_projection() -> Result<()> {
        let mut stats = RenderAccum::default();
        assert!(QueueCheck::Standard.verify(&stats).is_err());
        let mut frame = RenderThreadMetrics::default();
        frame.gpu_stream.gpu_scene_instances = 4;
        frame.gpu_stream.effective_cluster_tris_main = 64;
        frame.gpu_stream.vsm_pages_requested = 8;
        frame.gpu_stream.vsm_dirty_updates = 4;
        stats.record(&frame, 0, 0, false, &mut None)?;
        QueueCheck::Standard.verify(&stats)?;
        assert!(QueueCheck::Vsm.verify(&stats).is_err());
        frame.gpu_stream.vsm_cache_hits = 4;
        frame.frame_id = 1;
        frame.gpu_memory.frame_id = 1;
        stats.record(&frame, 0, 1, false, &mut None)?;
        assert!(QueueCheck::Vsm.verify(&stats).is_err());
        frame.gpu_stream.shadow_bricks = 64;
        frame.frame_id = 2;
        frame.gpu_memory.frame_id = 2;
        stats.record(&frame, 0, 2, false, &mut None)?;
        QueueCheck::Vsm.verify(&stats)
    }
}
