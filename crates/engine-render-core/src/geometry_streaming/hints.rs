//! Per-asset projected-error view hints driving proactive CPU `.ndag` page prefetch.

use super::GeometryStreamingSystem;
use anyhow::Result;
use engine_assets::{GpuPagedClusterGroup, PageStreamingState};

/// Parent cut error per logical page, reduced once at registration. The
/// renderer only needs a single maximum projected scale across instances.
pub(super) struct ViewHints {
    pub(super) errors: Vec<f32>,
    // Streaming-page offsets that crossed a threshold but did not fit
    // the admission budget. Resident pages never enter this list.
    pub(super) deferred: Vec<u32>,
    pub(super) pixels_per_unit: f32,
    pub(super) previous: f32,
}

impl ViewHints {
    pub(super) const THRESHOLD: f32 = GeometryStreamingSystem::BASE_ERROR_PX / 1.2;

    pub(super) fn projected_error(&self, index: usize) -> f32 {
        self.errors[index] * self.previous
    }

    pub(super) fn still_needed(&self, index: usize) -> bool {
        self.projected_error(index) >= Self::THRESHOLD
    }

    pub(super) fn new(groups: &[GpuPagedClusterGroup], roots: u32, streams: usize) -> Self {
        let mut errors = vec![0.0_f32; streams];
        for g in groups {
            let page = g.count_and_page >> 16;
            if let Some(i) = page.checked_sub(roots)
                && let Some(error) = errors.get_mut(i as usize)
                && g.parent_error.is_finite()
            {
                *error = error.max(g.parent_error);
            }
        }
        Self {
            errors,
            deferred: Vec::new(),
            pixels_per_unit: 0.,
            previous: 0.,
        }
    }

    /// A page may contain fixups for a finer cut even if its own screen
    /// error is small. Propagate projected demand up the topological order
    /// once, so all prefetch parents survive the same upload backlog.
    pub(super) fn propagate(
        &mut self,
        roots: u32,
        pages: &[PageStreamingState],
        deps: &[u32],
    ) -> Result<()> {
        let start = roots as usize;
        debug_assert_eq!(pages.len(), start + self.errors.len());
        for (i, state) in pages[start..].iter().enumerate().rev() {
            let first = state.deps_start as usize;
            let parents = deps
                .get(first..first + usize::from(state.deps_count))
                .ok_or_else(|| anyhow::anyhow!("invalid page dependency range"))?;
            for &page in parents {
                if let Some(parent) = page.checked_sub(roots) {
                    let parent = parent as usize;
                    anyhow::ensure!(parent < i, "unordered geometry page dependency");
                    self.errors[parent] = self.errors[parent].max(self.errors[i]);
                }
            }
        }
        Ok(())
    }

    pub(super) fn pause(&mut self) {
        // Do not acknowledge a finer cut until the dispatcher has room.
        self.previous = self.previous.min(std::mem::take(&mut self.pixels_per_unit));
        if self.previous == 0. {
            self.deferred.clear();
        }
    }

    pub(super) fn collect(
        &mut self,
        aid: u32,
        resident: &[Option<u32>],
        pending: &[bool],
        out: &mut Vec<(u32, u32)>,
    ) {
        let current = std::mem::take(&mut self.pixels_per_unit);
        let previous = std::mem::replace(&mut self.previous, current);
        let threshold = Self::THRESHOLD;
        let wanted = |i: usize, error: f32| {
            error * current >= threshold && resident[i].is_none() && !pending[i]
        };
        // Retry unmet work while the view still needs it. Any page that
        // crossed the threshold again is handled by the main scan below.
        for index in self.deferred.drain(..) {
            let i = index as usize;
            let error = self.errors[i];
            if error * previous >= threshold && wanted(i, error) {
                out.push((index, aid));
            }
        }
        // Lead the GPU cut by 20%. Never pin or refresh resident pages.
        if current > previous {
            for (i, &error) in self.errors.iter().enumerate() {
                if error * previous < threshold && wanted(i, error) {
                    out.push((i as u32, aid));
                }
            }
        }
    }
}
