//! Validate retired GPU work for reproducible benchmark routes.
use super::stats::RenderAccum;
use anyhow::{Context, Result, ensure};
use engine_runtime::RenderThreadMetrics;

/// A render reply carries current scene counters and GPU counters for the
/// previous submission in its slot. Derive the delay from the last warmup
/// reply, then require one contiguous feedback stream through the final frame.
pub(super) struct FeedbackWindow {
    first: u64,
    end: u64,
    next: u64,
    delay: u64,
    warmup_loss: Option<String>,
}

impl FeedbackWindow {
    pub(super) fn new(warmup: &RenderThreadMetrics, frames: u32) -> Result<Self> {
        let previous = warmup
            .gpu_stream
            .feedback_frame_id
            .context("missing GPU feedback after benchmark warmup")?;
        let delay = warmup.frame_id.checked_sub(previous);
        ensure!(
            warmup.fresh_delivery && matches!(delay, Some(1..=super::WARMUP_FRAMES)),
            "invalid warmup feedback {previous} for render frame {}",
            warmup.frame_id
        );
        let first = warmup
            .frame_id
            .checked_add(1)
            .context("frame ID overflow")?;
        let end = first
            .checked_add(u64::from(frames))
            .context("benchmark frame range overflow")?;
        Ok(Self {
            first,
            end,
            next: previous + 1,
            delay: warmup.frame_id - previous,
            warmup_loss: None,
        })
    }

    pub(super) fn accept(&mut self, metrics: &RenderThreadMetrics) -> Result<bool> {
        let gs = &metrics.gpu_stream;
        ensure!(
            metrics.fresh_delivery
                && self.next < self.end
                && gs.feedback_frame_id == Some(self.next)
                && metrics.frame_id.checked_sub(self.next) == Some(self.delay),
            "expected GPU feedback {} at delay {}, got {:?} for render frame {} (fresh={})",
            self.next,
            self.delay,
            gs.feedback_frame_id,
            metrics.frame_id,
            metrics.fresh_delivery
        );
        let frame = self.next;
        self.next += 1;
        if frame >= self.first {
            return Ok(true);
        }
        // Warmup cannot prove measured work, but never hide overflow or drops
        // previously visible to the queue gate during the first submissions.
        if self.warmup_loss.is_none()
            && (gs.traversal.overflow > 0 || gs.shadow_retried || gs.shadow_jobs_dropped != [0; 4])
        {
            self.warmup_loss = Some(format!(
                "warmup GPU feedback {frame}: DAG overflow {}, shadow retry {}, drops {:?}",
                gs.traversal.overflow, gs.shadow_retried, gs.shadow_jobs_dropped
            ));
        }
        Ok(false)
    }

    pub(super) fn pending(&self) -> u64 {
        self.end - self.next
    }

    fn verify(&self) -> Result<()> {
        ensure!(
            self.next == self.end,
            "missing GPU feedback at frame {}",
            self.next
        );
        if let Some(loss) = &self.warmup_loss {
            anyhow::bail!("{loss}");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QueueCheck {
    /// Normal load must not trigger queue recovery or drop work.
    Standard,
    /// Also prove that the route exercised cached shadows and voxel casters.
    Vsm,
}

impl QueueCheck {
    pub(super) fn verify(self, stats: &RenderAccum) -> Result<()> {
        if let Some(window) = &stats.feedback {
            window.verify()?;
        }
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

    fn reply(frame: u64) -> RenderThreadMetrics {
        let mut m = RenderThreadMetrics {
            frame_id: frame,
            fresh_delivery: true,
            ..Default::default()
        };
        m.gpu_memory.frame_id = frame;
        m.gpu_stream.feedback_frame_id = Some(frame - 2);
        m
    }

    #[test]
    fn checked_feedback_excludes_unrelated_warmup_geometry() -> Result<()> {
        let mut stats = RenderAccum::checked(&reply(10), 1)?;
        let mut first = reply(11);
        first.gpu_stream.gpu_scene_instances = 4;
        first.gpu_stream.effective_cluster_tris_main = 64;
        stats.record(&first, 11, 0, false, &mut None)?;
        stats.record_feedback(&reply(12), false)?;
        stats.record_feedback(&reply(13), false)?;
        assert_eq!(stats.sum_instances, 4);
        assert_eq!(stats.sum_eff_tris_main, 0);
        let err = QueueCheck::Standard.verify(&stats).unwrap_err();
        assert!(err.to_string().contains("no rendered geometry"));
        Ok(())
    }

    #[test]
    fn checked_feedback_preserves_warmup_loss_and_checks_the_final_slot_once() -> Result<()> {
        for overflow in [None, Some(9), Some(12)] {
            let mut stats = RenderAccum::checked(&reply(10), 2)?;
            for frame in 11..=14 {
                let mut m = reply(frame);
                let gs = &mut m.gpu_stream;
                gs.gpu_scene_instances = if frame <= 12 { 4 } else { 100 };
                gs.traversal.overflow = u32::from(gs.feedback_frame_id == overflow);
                gs.ray_dyn_instances[2] = u32::from(frame > 12);
                if frame == 14 {
                    gs.effective_indexed_tris_main = 17;
                    gs.vsm_pages_requested = 8;
                    gs.vsm_cache_hits = 3;
                    gs.vsm_dirty_updates = 5;
                    gs.shadow_bricks = 12;
                }
                if frame <= 12 {
                    stats.record(&m, 11, (frame - 11) as u32, false, &mut None)?;
                } else {
                    stats.record_feedback(&m, false)?;
                }
                if frame < 14 {
                    let err = QueueCheck::Vsm.verify(&stats).unwrap_err();
                    assert!(err.to_string().contains("missing GPU feedback"));
                }
            }
            assert_eq!((stats.sum_instances, stats.ray_dyn_dropped), (8, 0));
            assert_eq!((stats.indexed_main, stats.sum_vsm_req), (17, 8));
            assert_eq!(stats.dag_overflow_frames, u32::from(overflow == Some(12)));
            assert_eq!(QueueCheck::Vsm.verify(&stats).is_ok(), overflow.is_none());
            assert!(stats.record_feedback(&reply(15), false).is_err());
        }
        Ok(())
    }

    #[test]
    fn missing_replayed_or_misstamped_feedback_is_rejected() -> Result<()> {
        let mut window = FeedbackWindow::new(&reply(10), 2)?;
        for id in [None, Some(8), Some(10)] {
            let mut m = reply(11);
            m.gpu_stream.feedback_frame_id = id;
            assert!(window.accept(&m).is_err());
        }
        let mut stale = reply(11);
        stale.fresh_delivery = false;
        assert!(window.accept(&stale).is_err());
        stale.fresh_delivery = true;
        stale.frame_id = 12;
        assert!(window.accept(&stale).is_err());
        assert!(!window.accept(&reply(11))?);
        assert!(window.accept(&reply(11)).is_err());
        assert!(!window.accept(&reply(12))?);
        assert!(window.accept(&reply(13))?);
        assert!(window.accept(&reply(14))?);
        window.verify()?;
        Ok(())
    }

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
