//! Bank channel indices stay stable across graph tasks, masks and mirrors.
//! No selection means dense. An empty selection still computes root and values.
use crate::CompactPose;

#[derive(Clone, Copy, Default)]
pub(crate) struct BoneDemand<'a>(Option<&'a [usize]>);

impl<'a> BoneDemand<'a> {
    pub(crate) fn sparse(indices: &'a [usize]) -> Self {
        debug_assert!(indices.windows(2).all(|w| w[0] < w[1]));
        Self(Some(indices))
    }

    pub(crate) fn channels(self) -> Option<&'a [usize]> {
        self.0
    }

    pub(crate) fn contains(self, index: usize) -> bool {
        self.0
            .is_none_or(|indices| indices.binary_search(&index).is_ok())
    }

    pub(crate) fn count(self, total: usize) -> usize {
        self.0.map_or(total, <[usize]>::len)
    }

    #[inline]
    pub(crate) fn for_each_mut<T>(self, values: &mut [T], mut f: impl FnMut(usize, &mut T)) {
        if let Some(indices) = self.0 {
            for &i in indices {
                let Some(value) = values.get_mut(i) else {
                    break;
                };
                f(i, value);
            }
        } else {
            for (i, value) in values.iter_mut().enumerate() {
                f(i, value);
            }
        }
    }
}

/// The bank validates parent-before-child order at load time. Mesh-space
/// rotations depend on this hierarchy even when mesh joint indices differ.
pub(crate) fn close_parents(needed: &mut [bool], parents: &[Option<u16>]) {
    debug_assert_eq!(needed.len(), parents.len());
    for (j, &parent) in parents.iter().enumerate().rev() {
        if needed[j]
            && let Some(p) = parent
        {
            needed[usize::from(p)] = true;
        }
    }
}

impl CompactPose {
    /// A sparse copy never exposes an unrelated actor's worker scratch.
    pub(crate) fn copy_from_demanded(&mut self, src: &Self, demand: BoneDemand<'_>) {
        let Some(channels) = demand.channels() else {
            return self.copy_from(src);
        };
        self.hip = src.hip;
        self.values.clone_from(&src.values);
        for &i in channels {
            self.rotations[i] = src.rotations[i];
        }
    }
}
