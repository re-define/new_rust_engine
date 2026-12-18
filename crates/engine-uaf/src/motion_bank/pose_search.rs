//! Configurable pose matching. Feature extraction is shared by indexing,
//! runtime queries and diagnostics. Filtering never changes the query vector.
mod database;
pub use database::{DatabaseId, DatabaseSet};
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
    databases: Option<Vec<database::Spec>>,
    #[serde(default)]
    normalize: bool,
}

pub(super) struct PoseSearch {
    databases: Vec<database::Database>,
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
        let databases = database::compile(self, config.databases)?;
        self.pose_search = Some(Box::new(PoseSearch {
            schema,
            matrix,
            databases,
        }));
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
        let mut result = Closest {
            bank: self,
            request: q,
            query,
            index,
            evaluated: 0,
            score: f64::INFINITY,
            best: None,
        };
        for db in &index.databases {
            if database::selected(q.actor, db.id) {
                for &sample in &db.samples {
                    result.visit(db, sample);
                }
            }
        }
        result.best.map(|hit| SearchHit {
            evaluated: result.evaluated,
            ..hit
        })
    }
}

struct Closest<'a> {
    bank: &'a MotionBank,
    request: &'a PoseQuery<'a>,
    query: &'a [f32],
    index: &'a PoseSearch,
    evaluated: usize,
    score: f64,
    best: Option<SearchHit>,
}
impl Closest<'_> {
    fn visit(&mut self, db: &database::Database, i: usize) {
        let Some(penalty) = self.request.adjustment(self.bank, i) else {
            return;
        };
        let start = i * self.query.len();
        let feature = distance(
            self.query,
            &self.index.matrix[start..start + self.query.len()],
        );
        let adjustment = db.bias + penalty;
        let score = feature + adjustment as f64;
        self.evaluated += 1;
        if !score.is_finite() || feature > f32::MAX as f64 || score > f32::MAX as f64 {
            return;
        }
        let key =
            |db: Option<DatabaseId>, i: usize| (i != self.request.actor.current_sample, db, i);
        if score < self.score
            || (score == self.score
                && self
                    .best
                    .is_none_or(|b| key(Some(db.id), i) < key(b.database, b.sample_index)))
        {
            self.score = score;
            self.best = Some(SearchHit {
                database: Some(db.id),
                sample_index: i,
                feature_cost: feature as f32,
                adjustment,
                cost: score.max(0.) as f32,
                evaluated: 0,
            });
        }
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
