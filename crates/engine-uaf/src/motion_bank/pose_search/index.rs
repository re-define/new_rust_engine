//! Accelerated spatial indices for configurable Pose Search databases,
//! mirroring UE6 `FPoseSearchDatabase` PCA KD-Tree and Vantage-Point Tree (VP-Tree)
//! search modes with exact branch-and-bound pruning.

mod pca_kd;
mod vp_tree;

use pca_kd::PcaKdTreeIndex;
use serde::Deserialize;
use vp_tree::VpTreeIndex;

const LEAF_SIZE: usize = 16;
const STACK_DEPTH: usize = 128;

/// Index acceleration mode selectable in `pose-search.json` (`"index"`),
/// mirroring UE6 `EPoseSearchMode` (`BruteForce`, `PCAKDTree`, `VPTree`).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PoseSearchIndexMode {
    #[default]
    PcaKdTree,
    VpTree,
    BruteForce,
}

pub(super) struct FeatureTable<'a> {
    pub samples: &'a [usize],
    pub matrix: &'a [f32],
    pub dims: usize,
}

pub(super) enum DatabaseIndex {
    PcaKdTree(PcaKdTreeIndex),
    VpTree(VpTreeIndex),
    BruteForce,
}

impl DatabaseIndex {
    pub fn build(
        mode: PoseSearchIndexMode,
        samples: &[usize],
        matrix: &[f32],
        dims: usize,
    ) -> Self {
        if samples.len() <= LEAF_SIZE || dims == 0 {
            return Self::BruteForce;
        }
        match mode {
            PoseSearchIndexMode::PcaKdTree => {
                Self::PcaKdTree(PcaKdTreeIndex::build(samples, matrix, dims))
            }
            PoseSearchIndexMode::VpTree => Self::VpTree(VpTreeIndex::build(samples, matrix, dims)),
            PoseSearchIndexMode::BruteForce => Self::BruteForce,
        }
    }

    /// Visit candidates in this database, pruning subtrees that mathematically
    /// cannot beat the current best score given `min_adjustment` (minimum possible
    /// additive cost bias for any sample in this database). `visit` evaluates a
    /// sample and returns the latest best score.
    pub fn search(
        &self,
        query: &[f32],
        table: FeatureTable<'_>,
        min_adjustment: f64,
        initial_best: f64,
        mut visit: impl FnMut(usize) -> f64,
    ) {
        match self {
            Self::BruteForce => {
                for &sample in table.samples {
                    visit(sample);
                }
            }
            Self::PcaKdTree(tree) => {
                tree.search(query, min_adjustment, initial_best, &mut visit);
            }
            Self::VpTree(tree) => {
                tree.search(query, table.matrix, table.dims, min_adjustment, &mut visit);
            }
        }
    }
}

/// Inline traversal stack avoiding heap allocations for trees up to `STACK_DEPTH` levels deep.
struct SmallStack<T: Copy> {
    inline: [T; STACK_DEPTH],
    top: usize,
    overflow: Vec<T>,
}

impl<T: Copy> SmallStack<T> {
    #[inline]
    fn new(root: T) -> Self {
        Self {
            inline: [root; STACK_DEPTH],
            top: 1,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, item: T) {
        if self.overflow.is_empty() && self.top < STACK_DEPTH {
            self.inline[self.top] = item;
            self.top += 1;
        } else {
            self.overflow.push(item);
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        if let Some(item) = self.overflow.pop() {
            Some(item)
        } else if self.top > 0 {
            self.top -= 1;
            Some(self.inline[self.top])
        } else {
            None
        }
    }
}
