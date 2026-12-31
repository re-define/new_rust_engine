//! Configurable pose matching following UE6 `PoseSearch` / `UAFPoseSearch`:
//! shared feature extraction, per-database PCA KD-Tree / VP-Tree / BruteForce
//! indexing, interrupt modes, transition-block / cost-modifier / event-tag
//! annotations, and diagnostics. Filtering never changes the query vector.
mod chooser;
mod database;
pub use database::{DatabaseId, DatabaseSet};
mod features;
mod index;
pub use index::PoseSearchIndexMode;

use super::{MotionBank, SearchHit};
use crate::UafInstance;
use anyhow::{Context, Result, ensure};
use engine_core::motion::TrajectoryPrediction;
use serde::Deserialize;
use std::ops::Range;

/// Interrupt behavior for Motion Matching queries, mirroring UE6 `EPoseSearchInterruptMode`.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PoseSearchInterruptMode {
    /// Normal cooldown/continuing-pose cadence.
    #[default]
    DoNotInterrupt,
    /// Immediately re-search when the active database set changes, keeping continuing-pose bias if still valid.
    InterruptOnDatabaseChange,
    /// Immediately re-search on database change and invalidate the continuing pose (bias = 0, ignore continuing preference).
    InterruptOnDatabaseChangeAndInvalidateContinuingPose,
    /// Immediately force a search on the next tick regardless of cooldown, keeping continuing-pose evaluation.
    ForceInterrupt,
    /// Immediately force a search and invalidate the continuing pose completely.
    ForceInterruptAndInvalidateContinuingPose,
}

impl PoseSearchInterruptMode {
    #[inline]
    pub fn forces_search(self) -> bool {
        matches!(
            self,
            Self::ForceInterrupt | Self::ForceInterruptAndInvalidateContinuingPose
        )
    }

    #[inline]
    pub fn interrupts_on_database_change(self) -> bool {
        !matches!(self, Self::DoNotInterrupt)
    }

    #[inline]
    pub fn invalidates_continuing_pose(self) -> bool {
        matches!(
            self,
            Self::InterruptOnDatabaseChangeAndInvalidateContinuingPose
                | Self::ForceInterruptAndInvalidateContinuingPose
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    channels: Vec<features::Channel>,
    databases: Option<Vec<database::Spec>>,
    database_chooser: Option<chooser::Spec>,
    #[serde(default)]
    normalize: bool,
    #[serde(default)]
    index: PoseSearchIndexMode,
}

pub(super) struct PoseSearch {
    databases: Vec<database::Database>,
    chooser: Option<Box<chooser::Table>>,
    schema: features::Schema,
    matrix: Vec<f32>,
    index_mode: PoseSearchIndexMode,
}

pub struct PoseQuery<'a> {
    pub actor: &'a UafInstance,
    pub trajectory: &'a TrajectoryPrediction,
    pub continuing_bias: f32,
    pub allowed_range: Option<&'a Range<usize>>,
    pub exclude_near: Option<usize>,
    /// Optional UE6 PoseSearch Event Tag filter (only searches samples tagged with this event).
    pub event_tag: Option<&'a str>,
    /// When true (from `PoseSearchInterruptMode::*InvalidateContinuingPose`), the
    /// continuing pose receives no continuation bias and is treated as a fresh transition.
    pub invalidate_continuing_pose: bool,
}
impl<'a> PoseQuery<'a> {
    pub fn new(actor: &'a UafInstance, trajectory: &'a TrajectoryPrediction) -> Self {
        Self {
            actor,
            trajectory,
            continuing_bias: 0.,
            allowed_range: None,
            exclude_near: None,
            event_tag: None,
            invalidate_continuing_pose: false,
        }
    }
}

impl MotionBank {
    /// Every database compiled from a schema shares its unique generation.
    pub(crate) fn pose_query_generation(&self) -> Option<DatabaseId> {
        self.pose_search.as_ref()?.databases.first().map(|db| db.id)
    }

    pub(super) fn pose_query_inputs(&self) -> Box<[usize]> {
        self.pose_search
            .as_ref()
            .map_or_else(Default::default, |index| index.schema.rotation_inputs(self))
    }

    /// Build against this exact bank. Install atomically after validation.
    pub fn set_pose_search(&mut self, json: &[u8]) -> Result<()> {
        let config: Config = serde_json::from_slice(json)?;
        let (schema, matrix) = features::Schema::compile(config.channels, config.normalize, self)?;
        let dims = schema.width();
        let databases = database::compile(self, config.databases, config.index, &matrix, dims)?;
        let chooser = config
            .database_chooser
            .map(|spec| spec.compile(&databases))
            .transpose()?;
        self.pose_search = Some(Box::new(PoseSearch {
            chooser,
            schema,
            matrix,
            databases,
            index_mode: config.index,
        }));
        Ok(())
    }

    pub fn pose_search_dimensions(&self) -> Option<usize> {
        self.pose_search.as_ref().map(|s| s.schema.width())
    }

    pub fn pose_search_index_mode(&self) -> Option<PoseSearchIndexMode> {
        self.pose_search.as_ref().map(|s| s.index_mode)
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
        let dims = index.schema.width();
        let continuing_bias = if q.invalidate_continuing_pose {
            0.0
        } else {
            q.continuing_bias
        };
        let mut result = Closest {
            bank: self,
            request: q,
            continuing_bias,
            query,
            index,
            evaluated: 0,
            score: f64::INFINITY,
            best: None,
            seeded: None,
        };

        // Seed the continuing pose first when valid so branch-and-bound indices
        // start with a tight upper bound right at the root.
        let current = q.actor.current_sample;
        if !q.invalidate_continuing_pose && q.event_tag.is_none() {
            for db in &index.databases {
                if database::selected(q.actor, db.id) && db.samples.binary_search(&current).is_ok()
                {
                    result.visit(db, current);
                    result.seeded = Some((db.id, current));
                    break;
                }
            }
        }

        for db in &index.databases {
            if !database::selected(q.actor, db.id) {
                continue;
            }
            if let Some(tag) = q.event_tag {
                if let Some(tagged) = db.event_tags.get(tag) {
                    for &sample in tagged {
                        result.visit(db, sample);
                    }
                }
                continue;
            }
            let min_adj = db.min_possible_adjustment(continuing_bias);
            let initial_best = result.score;
            db.index.search(
                query,
                index::FeatureTable {
                    samples: &db.samples,
                    matrix: &index.matrix,
                    dims,
                },
                min_adj,
                initial_best,
                |sample| {
                    if result.seeded != Some((db.id, sample)) {
                        result.visit(db, sample);
                    }
                    result.score
                },
            );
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
    continuing_bias: f32,
    query: &'a [f32],
    index: &'a PoseSearch,
    evaluated: usize,
    score: f64,
    best: Option<SearchHit>,
    seeded: Option<(DatabaseId, usize)>,
}
impl Closest<'_> {
    fn visit(&mut self, db: &database::Database, i: usize) {
        let is_continuing =
            !self.request.invalidate_continuing_pose && self.request.actor.current_sample == i;
        // UE6 `BlockTransition` windows permit staying on the continuing pose
        // while preventing fresh transitions *into* the blocked window.
        if !is_continuing && db.is_blocked(i) {
            return;
        }
        let Some(penalty) = self.request.adjustment(self.bank, i, self.continuing_bias) else {
            return;
        };
        let start = i * self.query.len();
        let feature = distance(
            self.query,
            &self.index.matrix[start..start + self.query.len()],
        );
        let adjustment = db.bias + db.sample_cost_bias(i) + penalty;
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
    fn adjustment(&self, bank: &MotionBank, i: usize, continuing_bias: f32) -> Option<f32> {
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
        Some(
            if !self.invalidate_continuing_pose && self.actor.current_sample == i {
                -continuing_bias
            } else if self.actor.reselect_history.iter().any(|&h| nearby(h, 10)) {
                1.5
            } else {
                0.
            },
        )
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
