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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_are_page_scoped_and_do_not_pin_resident_pages() {
        let group = |page: u32, error| GpuPagedClusterGroup {
            count_and_page: (page << 16) | 1,
            parent_error: error,
            ..Default::default()
        };
        let mut hints = ViewHints::new(
            &[
                group(0, f32::INFINITY),
                group(1, 0.5),
                group(1, 1.0),
                group(2, 0.25),
            ],
            1,
            2,
        );
        let mut requests = Vec::new();
        // The two pages cross at one and four times the prefetch threshold.
        let first = ViewHints::THRESHOLD;
        let second = 4. * first;
        hints.pixels_per_unit = first.next_down();
        hints.collect(7, &[None, None], &[false; 2], &mut requests);
        assert!(requests.is_empty());
        for scale in [first, first.next_up(), 2. * first, second.next_down()] {
            hints.pixels_per_unit = scale;
            hints.collect(7, &[None, None], &[false; 2], &mut requests);
        }
        assert_eq!(requests, [(0, 7)]);
        hints.pixels_per_unit = second;
        hints.collect(7, &[None, None], &[false; 2], &mut requests);
        assert_eq!(requests, [(0, 7), (1, 7)]);
        hints.collect(7, &[None, None], &[false; 2], &mut requests);
        hints.pixels_per_unit = second;
        hints.collect(7, &[Some(0), None], &[false, true], &mut requests);
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn prefetch_error_reaches_all_ancestors_and_rejects_invalid_chains() -> Result<()> {
        // Index zero is the pinned root. Page 4 depends on two branches sharing 1.
        let mut hints = ViewHints::new(&[], 1, 5);
        hints.errors = vec![0.1, 0.2, 0.3, 2.5, 0.4];
        let mut pages = [PageStreamingState::default(); 6];
        let deps = [0, 1, 1, 2, 3];
        for (page, base, count) in [(1, 0, 1), (2, 1, 1), (3, 2, 1), (4, 3, 2)] {
            pages[page].deps_start = base;
            pages[page].deps_count = count;
        }
        hints.propagate(1, &pages, &deps)?;
        assert_eq!(hints.errors, [2.5, 2.5, 2.5, 2.5, 0.4]);
        assert!(hints.propagate(1, &pages, &deps[..4]).is_err());
        assert!(hints.propagate(1, &pages, &[0, 1, 1, 4, 3]).is_err());
        Ok(())
    }

    #[test]
    fn a_deferred_hint_cools_on_retreat_and_a_paused_hint_resumes() {
        let mut hints = ViewHints {
            errors: vec![1., 0.5],
            deferred: vec![0, 1],
            pixels_per_unit: 1.5 * ViewHints::THRESHOLD,
            previous: 4. * ViewHints::THRESHOLD,
        };
        let mut requests = Vec::new();
        hints.collect(7, &[None; 2], &[false; 2], &mut requests);
        assert_eq!(requests, [(0, 7)]);
        assert!(hints.deferred.is_empty());
        hints.pixels_per_unit = 4. * ViewHints::THRESHOLD;
        hints.pause();
        hints.pixels_per_unit = 4. * ViewHints::THRESHOLD;
        hints.collect(7, &[None; 2], &[true, false], &mut requests);
        assert_eq!(requests, [(0, 7), (1, 7)]);
    }
}
