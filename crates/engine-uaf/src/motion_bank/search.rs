//! PCA candidate pruning and exact feature scoring shared by both motion queries.
mod validation;
const STACK_DEPTH: usize = 64;
use super::{Feature24, Point6};
use serde::Deserialize;
use std::ops::Range;

#[derive(Clone, Debug, Deserialize)]
struct KdNode {
    low: Point6,
    high: Point6,
    first: usize,
    count: usize,
}

impl KdNode {
    #[inline]
    fn lower_bound_sq(&self, p: &Point6) -> f32 {
        let mut s = 0.0f32;
        for (i, &component) in p.iter().enumerate() {
            let d = (self.low[i] - component)
                .max(component - self.high[i])
                .max(0.0);
            s += d * d;
        }
        s
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct PcaKdTree {
    pub mean: Feature24,
    pub gain: Feature24,
    pub axes: [Feature24; 6],
    nodes: Vec<KdNode>,
    order: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SearchHit {
    pub database: Option<super::DatabaseId>,
    pub sample_index: usize,
    /// Final nonnegative score, including continuation bias or history penalty.
    pub cost: f32,
    pub feature_cost: f32,
    pub adjustment: f32,
    pub evaluated: usize,
}

/// Candidate filter and biasing parameters for `PcaKdTree::query_filtered`.
#[derive(Clone, Copy, Debug, Default)]
pub struct KdQueryFilter<'a> {
    pub current_sample: usize,
    pub continuing_bias: f32,
    pub allowed_range: Option<&'a Range<usize>>,
    pub valid_runway: &'a [bool],
    pub reselect_history: &'a [usize],
    pub exclude_near: Option<usize>,
}

impl PcaKdTree {
    pub fn project(&self, f: &Feature24) -> Point6 {
        let mut p = [0.0f32; 6];
        for (axis_idx, axis) in self.axes.iter().enumerate() {
            let mut dot = 0.0f32;
            for i in 0..24 {
                dot += (f[i] - self.mean[i]) * self.gain[i] * axis[i];
            }
            p[axis_idx] = dot;
        }
        p
    }

    /// Branch-and-bound 6-D PCA KD-Tree search with 24-D exact feature scoring
    /// and continuing-pose cost bias to eliminate high-frequency clip thrashing.
    pub fn query(
        &self,
        query: &Feature24,
        samples: &[Feature24],
        current_sample: usize,
        continuing_bias: f32,
    ) -> Option<SearchHit> {
        let seed = current_sample.min(samples.len().saturating_sub(1));
        self.search(
            query,
            samples,
            seed,
            |idx| {
                Some(if idx == current_sample {
                    -continuing_bias
                } else {
                    0.0
                })
            },
            Some(-continuing_bias),
        )
    }

    /// Restrict candidates by range and available runway, penalizing recent poses.
    pub fn query_filtered(
        &self,
        query: &Feature24,
        samples: &[Feature24],
        filter: &KdQueryFilter<'_>,
    ) -> Option<SearchHit> {
        if self.nodes.is_empty() || samples.is_empty() {
            return None;
        }
        let in_allowed = |idx: usize| {
            filter
                .allowed_range
                .is_none_or(|range| range.contains(&idx))
                && filter.exclude_near.is_none_or(|ex| idx.abs_diff(ex) > 28)
                && filter.valid_runway.get(idx).copied().unwrap_or(true)
        };
        let continuing = filter.current_sample < samples.len() && in_allowed(filter.current_sample);
        let seed = if continuing {
            filter.current_sample
        } else {
            filter
                .allowed_range
                .map_or(0, |r| r.start.min(samples.len() - 1))
        };
        self.search(
            query,
            samples,
            seed,
            |idx| {
                if !in_allowed(idx) {
                    return None;
                }
                Some(if idx == filter.current_sample {
                    -filter.continuing_bias
                } else if filter
                    .reselect_history
                    .iter()
                    .any(|&h| h != usize::MAX && idx.abs_diff(h) <= 10)
                {
                    1.5
                } else {
                    0.0
                })
            },
            continuing.then_some(-filter.continuing_bias),
        )
    }

    /// Bounds prune in six dimensions. The policy rejects a candidate with
    /// None or adjusts its exact 24-dimensional score. A filtered seed can
    /// never become a hit just because all other candidates were rejected.
    fn search(
        &self,
        query: &Feature24,
        samples: &[Feature24],
        seed: usize,
        adjustment: impl Fn(usize) -> Option<f32>,
        initial: Option<f32>,
    ) -> Option<SearchHit> {
        if self.nodes.is_empty() || samples.is_empty() || !query.iter().all(|x| x.is_finite()) {
            return None;
        }
        let mut best = SearchHit {
            database: None,
            sample_index: seed,
            cost: f32::INFINITY,
            feature_cost: 0.,
            adjustment: 0.,
            evaluated: 0,
        };
        if let Some(bias) = initial {
            best.feature_cost = self.weighted_dist_sq(query, &samples[seed]);
            best.adjustment = bias;
            if best.feature_cost.is_finite() && bias.is_finite() {
                best.cost = (best.feature_cost + bias).max(0.);
                best.evaluated = 1;
            }
        }
        let projected = self.project(query);
        let mut inline = [0usize; STACK_DEPTH];
        let mut len = 1usize;
        let mut overflow: Vec<usize> = Vec::new();
        let mut budget = self.nodes.len();
        while len > 0 || !overflow.is_empty() {
            budget = budget.checked_sub(1)?;
            let idx = if let Some(top) = overflow.pop() {
                top
            } else {
                len -= 1;
                inline[len]
            };
            let node = &self.nodes[idx];
            if node.lower_bound_sq(&projected) >= best.cost {
                continue;
            }
            if node.count > 0 {
                let end = node.first.checked_add(node.count)?;
                for &idx in self.order.get(node.first..end)? {
                    let Some(sample) = samples.get(idx) else {
                        continue;
                    };
                    let Some(bias) = adjustment(idx) else {
                        continue;
                    };
                    let feature_cost = self.weighted_dist_sq(query, sample);
                    if !feature_cost.is_finite() || !bias.is_finite() {
                        continue;
                    }
                    let cost = (feature_cost + bias).max(0.0);
                    best.evaluated += 1;
                    if cost < best.cost {
                        best.cost = cost;
                        best.feature_cost = feature_cost;
                        best.adjustment = bias;
                        best.sample_index = idx;
                    }
                }
            } else {
                let left = node.first;
                let right = left.checked_add(1)?;
                if right >= self.nodes.len() {
                    continue;
                }
                let dl = self.nodes[left].lower_bound_sq(&projected);
                let dr = self.nodes[right].lower_bound_sq(&projected);
                // Push far first. Ties visit the right subtree first, as in
                // the serialized tree's original traversal.
                let mut children = [(left, dl), (right, dr)];
                if dl < dr {
                    children.swap(0, 1);
                }
                for (child, distance) in children {
                    if distance < best.cost {
                        if overflow.is_empty() && len < STACK_DEPTH {
                            inline[len] = child;
                            len += 1;
                        } else {
                            overflow.push(child);
                        }
                    }
                }
            }
        }
        best.cost.is_finite().then_some(best)
    }

    #[inline]
    fn weighted_dist_sq(&self, a: &Feature24, b: &Feature24) -> f32 {
        let mut sum = 0.0f32;
        for i in 0..24 {
            let d = (a[i] - b[i]) * self.gain[i];
            sum += d * d;
        }
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(first: usize, count: usize) -> KdNode {
        KdNode {
            first,
            count,
            low: [0.; 6],
            high: [0.; 6],
        }
    }

    #[test]
    fn search_respects_bias_history_filters_and_tie_order() {
        let tree = PcaKdTree {
            mean: [0.; 24],
            gain: [1.; 24],
            axes: [[0.; 24]; 6],
            nodes: vec![node(1, 0), node(0, 2), node(2, 2)],
            order: vec![0, 1, 31, 99],
        };
        let mut samples = [[0.; 24]; 32];
        samples[0][0] = 2.;
        samples[1][0] = 1.;
        samples[31][0] = -1.;
        let query = [0.; 24];
        let hit = tree.query(&query, &samples, 0, 0.).unwrap();
        assert_eq!((hit.sample_index, hit.cost, hit.evaluated), (31, 1., 4));
        let all = tree
            .query_filtered(&query, &samples, &KdQueryFilter::default())
            .unwrap();
        assert_eq!((all.sample_index, all.cost, all.evaluated), (31, 1., 4));
        assert_eq!(
            tree.query(&query, &samples, 0, 3.5).unwrap().sample_index,
            0
        );
        let recent = tree
            .query_filtered(
                &query,
                &samples,
                &KdQueryFilter {
                    reselect_history: &[31],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(recent.sample_index, 1);
        let exclude = tree
            .query_filtered(
                &query,
                &samples,
                &KdQueryFilter {
                    exclude_near: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(exclude.sample_index, 31);
        let empty = tree.query_filtered(
            &query,
            &samples,
            &KdQueryFilter {
                allowed_range: Some(&(1..2)),
                valid_runway: &[true, false],
                ..Default::default()
            },
        );
        assert!(empty.is_none());
        assert!(tree.query(&query, &[], 999, 1.).is_none());
    }
}
