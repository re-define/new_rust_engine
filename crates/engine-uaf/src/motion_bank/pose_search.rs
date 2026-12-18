//! Configurable pose matching. Feature extraction is shared by indexing,
//! runtime queries and diagnostics. Filtering never changes the query vector.
mod features;
use super::{MotionBank, SearchHit};
use crate::UafInstance;
use anyhow::{Context, Result, ensure};
use engine_core::motion::TrajectoryPrediction;
use serde::Deserialize;
use std::ops::Range;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    channels: Vec<features::Channel>,
    #[serde(default)]
    normalize: bool,
}

pub(super) struct PoseSearch {
    schema: features::Schema,
    matrix: Vec<f32>,
}

pub struct PoseQuery<'a> {
    pub actor: &'a UafInstance,
    pub trajectory: &'a TrajectoryPrediction,
    pub continuing_bias: f32,
    pub allowed_range: Option<&'a Range<usize>>,
    pub exclude_near: Option<usize>,
}
impl<'a> PoseQuery<'a> {
    pub fn new(actor: &'a UafInstance, trajectory: &'a TrajectoryPrediction) -> Self {
        Self {
            actor,
            trajectory,
            continuing_bias: 0.,
            allowed_range: None,
            exclude_near: None,
        }
    }
}

impl MotionBank {
    /// Build against this exact bank. Install atomically after validation.
    pub fn set_pose_search(&mut self, json: &[u8]) -> Result<()> {
        let config: Config = serde_json::from_slice(json)?;
        let (schema, matrix) = features::Schema::compile(config.channels, config.normalize, self)?;
        self.pose_search = Some(Box::new(PoseSearch { schema, matrix }));
        Ok(())
    }

    pub fn pose_search_dimensions(&self) -> Option<usize> {
        self.pose_search.as_ref().map(|s| s.schema.width())
    }

    pub fn matching_needs_feet(&self) -> bool {
        self.pose_search
            .as_ref()
            .map_or_else(|| self.kd_tree.is_some(), |s| s.schema.feet)
    }

    /// Per-channel squared errors in asset order. Opt-in, outside the hot path.
    pub fn channel_costs(&self, query: &PoseQuery, sample: usize) -> Option<Vec<f32>> {
        let index = self.pose_search.as_ref()?;
        let mut values = [0.; features::MAX_DIMS];
        let query = query_values(self, index, query, &mut values)?;
        let row = index
            .matrix
            .chunks_exact(index.schema.width())
            .nth(sample)?;
        Some(index.schema.costs(query, row))
    }

    pub fn match_pose(&self, q: &PoseQuery) -> Option<SearchHit> {
        let index = self.pose_search.as_ref()?;
        let mut values = [0.; features::MAX_DIMS];
        let query = query_values(self, index, q, &mut values)?;
        if !q.continuing_bias.is_finite() || q.continuing_bias < 0. {
            return None;
        }
        let mut best: Option<SearchHit> = None;
        let mut evaluated = 0;
        for (i, row) in index.matrix.chunks_exact(index.schema.width()).enumerate() {
            let Some(adjustment) = q.adjustment(self, i) else {
                continue;
            };
            let feature_cost = distance(query, row) as f32;
            let cost = (feature_cost + adjustment).max(0.);
            evaluated += 1;
            if cost.is_finite()
                && best.is_none_or(|b| {
                    cost < b.cost || (cost == b.cost && i == q.actor.current_sample)
                })
            {
                best = Some(SearchHit {
                    sample_index: i,
                    cost,
                    feature_cost,
                    adjustment,
                    evaluated: 0,
                });
            }
        }
        best.map(|h| SearchHit { evaluated, ..h })
    }
}

fn query_values<'a>(
    bank: &MotionBank,
    index: &PoseSearch,
    q: &PoseQuery,
    values: &'a mut [f32],
) -> Option<&'a [f32]> {
    let values = &mut values[..index.schema.width()];
    index.schema.query(bank, q, values)?;
    Some(values)
}

impl PoseQuery<'_> {
    fn adjustment(&self, bank: &MotionBank, i: usize) -> Option<f32> {
        // Adjacent numeric ranges can belong to unrelated clips.
        let nearby = |sample: usize, window: usize| {
            i.abs_diff(sample) <= window
                && bank.clip_by_sample.get(sample) == Some(&bank.clip_by_sample[i])
        };
        if !bank.valid_runway[i]
            || self.allowed_range.is_some_and(|r| !r.contains(&i))
            || self.exclude_near.is_some_and(|sample| nearby(sample, 28))
        {
            return None;
        }
        Some(if self.actor.current_sample == i {
            -self.continuing_bias
        } else if self.actor.reselect_history.iter().any(|&h| nearby(h, 10)) {
            1.5
        } else {
            0.
        })
    }
}
fn distance(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| {
            let d = x as f64 - y as f64;
            d * d
        })
        .sum()
}
