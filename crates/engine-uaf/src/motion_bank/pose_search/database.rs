//! Database membership, annotations (block-transition, cost-modifier, event-tags),
//! and per-database spatial acceleration index (`PCA KD-Tree` / `VP-Tree` / `BruteForce`).
use super::index::{DatabaseIndex, PoseSearchIndexMode};
use super::*;
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// Opaque across bank reloads. Checkpoints can copy IDs without copying assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DatabaseId {
    generation: u64,
    slot: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseSet(Arc<[DatabaseId]>);
impl DatabaseSet {
    pub fn ids(&self) -> &[DatabaseId] {
        &self.0
    }

    pub(super) fn resolve<'a>(
        databases: &[Database],
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self> {
        let names = names.into_iter();
        let mut ids = Vec::with_capacity(names.size_hint().0);
        for name in names {
            let db = databases
                .iter()
                .find(|db| db.name == name)
                .with_context(|| format!("unknown pose database '{name}'"))?;
            ids.push(db.id);
        }
        ensure!(!ids.is_empty(), "empty database selection");
        ids.sort_unstable_by_key(|d| d.slot);
        ids.dedup();
        Ok(Self(ids.into()))
    }
}

/// Phase window on a named clip (matching UE6 PoseSearch notify-state annotations).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BlockWindowSpec {
    clip: String,
    #[serde(default)]
    start_phase: f32,
    #[serde(default = "crate::unit_f32")]
    end_phase: f32,
}

/// Per-window additive cost modifier (matching UE6 `UAnimNotifyState_PoseSearchModifyCost`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CostModifierSpec {
    clip: String,
    #[serde(default)]
    start_phase: f32,
    #[serde(default = "crate::unit_f32")]
    end_phase: f32,
    cost_bias: f32,
}

/// Tagged pose event (matching UE6 `UAnimNotify_PoseSearchEvent` / Event-Tag search).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PoseEventSpec {
    clip: String,
    tag: String,
    #[serde(default)]
    phase: Option<f32>,
    #[serde(default)]
    start_phase: Option<f32>,
    #[serde(default)]
    end_phase: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    name: String,
    clips: Vec<String>,
    #[serde(default)]
    bias: f32,
    #[serde(default)]
    index: Option<PoseSearchIndexMode>,
    #[serde(default)]
    block_transitions: Vec<BlockWindowSpec>,
    #[serde(default)]
    cost_modifiers: Vec<CostModifierSpec>,
    #[serde(default)]
    events: Vec<PoseEventSpec>,
}

pub(super) struct Database {
    pub id: DatabaseId,
    pub name: String,
    pub bias: f32,
    pub samples: Vec<usize>,
    pub index: DatabaseIndex,
    /// Per-bank-sample flag: true when transitions *into* this sample are blocked.
    pub blocked: Vec<bool>,
    /// Per-bank-sample additive cost modifier bias (0.0 by default).
    pub cost_biases: Vec<f32>,
    /// Minimum possible `cost_biases[s]` across `samples`, used for exact branch-and-bound pruning.
    pub min_cost_bias: f32,
    /// Tagged pose event index (`tag` -> sorted deduplicated sample indices in this DB).
    pub event_tags: HashMap<String, Vec<usize>>,
}

impl Database {
    #[inline]
    pub fn is_blocked(&self, sample: usize) -> bool {
        self.blocked.get(sample).copied().unwrap_or(false)
    }

    #[inline]
    pub fn sample_cost_bias(&self, sample: usize) -> f32 {
        self.cost_biases.get(sample).copied().unwrap_or(0.0)
    }

    #[inline]
    pub fn min_possible_adjustment(&self, continuing_bias: f32) -> f64 {
        (self.bias as f64) + (self.min_cost_bias as f64) - (continuing_bias.max(0.0) as f64)
    }
}

fn clip_phase_range(
    bank: &MotionBank,
    clip: &str,
    start_phase: f32,
    end_phase: f32,
) -> Result<Range<usize>> {
    ensure!(
        start_phase.is_finite()
            && end_phase.is_finite()
            && (0.0..=1.0).contains(&start_phase)
            && (0.0..=1.0).contains(&end_phase)
            && start_phase <= end_phase,
        "invalid pose search annotation phase range [{start_phase}, {end_phase}] on clip '{clip}'"
    );
    let (range, _) = bank
        .clips
        .iter()
        .find(|(_, name)| name == clip)
        .with_context(|| format!("unknown clip '{clip}' in pose search annotation"))?;
    let len = range.len();
    if len == 0 {
        return Ok(range.start..range.start);
    }
    let last = len.saturating_sub(1) as f32;
    let lo = range.start + (start_phase * last).floor() as usize;
    let hi = (range.start + (end_phase * last).ceil() as usize + 1).min(range.end);
    Ok(lo..hi)
}

pub(super) fn compile(
    bank: &MotionBank,
    specs: Option<Vec<Spec>>,
    default_index: PoseSearchIndexMode,
    matrix: &[f32],
    dims: usize,
) -> Result<Vec<Database>> {
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let specs = specs.unwrap_or_else(|| {
        vec![Spec {
            name: "default".into(),
            clips: vec!["*".into()],
            bias: 0.,
            index: None,
            block_transitions: Vec::new(),
            cost_modifiers: Vec::new(),
            events: Vec::new(),
        }]
    });
    ensure!(!specs.is_empty(), "no pose databases configured");
    let mut databases = Vec::<Database>::with_capacity(specs.len());
    for (slot, spec) in specs.into_iter().enumerate() {
        ensure!(
            !spec.name.trim().is_empty() && !databases.iter().any(|d| d.name == spec.name),
            "invalid or duplicate pose database '{}'",
            spec.name
        );
        let id = DatabaseId { generation, slot };
        databases.push(compile_database(
            bank,
            spec,
            id,
            default_index,
            matrix,
            dims,
        )?);
    }
    Ok(databases)
}

fn compile_database(
    bank: &MotionBank,
    spec: Spec,
    id: DatabaseId,
    default_index: PoseSearchIndexMode,
    matrix: &[f32],
    dims: usize,
) -> Result<Database> {
    let name = spec.name;
    ensure!(spec.bias.is_finite(), "invalid cost in '{name}'");
    let mut included = vec![false; bank.clips.len()];
    for pattern in spec.clips {
        let prefix = pattern.strip_suffix('*');
        ensure!(
            !prefix.unwrap_or(&pattern).contains('*'),
            "expected a clip name or trailing wildcard in '{name}'"
        );
        let mut found = false;
        for ((_, clip), slot) in bank.clips.iter().zip(&mut included) {
            if prefix.map_or_else(|| clip == &pattern, |p| clip.starts_with(p)) {
                *slot = true;
                found = true;
            }
        }
        ensure!(found, "no clips matched '{pattern}' in '{name}'");
    }
    let samples = bank
        .clips
        .iter()
        .zip(included)
        .filter(|(_, use_clip)| *use_clip)
        .flat_map(|((range, _), _)| range.clone())
        .collect::<Vec<_>>();
    ensure!(!samples.is_empty(), "empty pose database '{name}'");

    let mut in_db = vec![false; bank.poses.len()];
    for &s in &samples {
        in_db[s] = true;
    }
    let annotations = compile_annotations(
        bank,
        &name,
        &in_db,
        &spec.block_transitions,
        &spec.cost_modifiers,
        &spec.events,
    )?;
    let mode = spec.index.unwrap_or(default_index);
    let index = DatabaseIndex::build(mode, &samples, matrix, dims);

    Ok(Database {
        id,
        name,
        bias: spec.bias,
        samples,
        index,
        blocked: annotations.blocked,
        cost_biases: annotations.cost_biases,
        min_cost_bias: annotations.min_cost_bias,
        event_tags: annotations.event_tags,
    })
}

struct CompiledAnnotations {
    blocked: Vec<bool>,
    cost_biases: Vec<f32>,
    min_cost_bias: f32,
    event_tags: HashMap<String, Vec<usize>>,
}

fn compile_annotations(
    bank: &MotionBank,
    name: &str,
    in_db: &[bool],
    block_transitions: &[BlockWindowSpec],
    cost_modifiers: &[CostModifierSpec],
    events: &[PoseEventSpec],
) -> Result<CompiledAnnotations> {
    let total_poses = in_db.len();
    let mut blocked = if block_transitions.is_empty() {
        Vec::new()
    } else {
        vec![false; total_poses]
    };
    for w in block_transitions {
        let r = clip_phase_range(bank, &w.clip, w.start_phase, w.end_phase)?;
        for s in r {
            if in_db[s] {
                blocked[s] = true;
            }
        }
    }

    let mut cost_biases = if cost_modifiers.is_empty() {
        Vec::new()
    } else {
        vec![0.0f32; total_poses]
    };
    let mut min_cost_bias = 0.0f32;
    for m in cost_modifiers {
        ensure!(m.cost_bias.is_finite(), "invalid cost_bias in '{name}'");
        let r = clip_phase_range(bank, &m.clip, m.start_phase, m.end_phase)?;
        for s in r {
            if in_db[s] {
                cost_biases[s] += m.cost_bias;
                min_cost_bias = min_cost_bias.min(cost_biases[s]);
            }
        }
    }

    let mut event_tags: HashMap<String, Vec<usize>> = HashMap::new();
    for ev in events {
        ensure!(
            !ev.tag.trim().is_empty(),
            "empty pose event tag in '{name}'"
        );
        let (lo, hi) = match (ev.phase, ev.start_phase, ev.end_phase) {
            (Some(p), None, None) => (p, p),
            (None, Some(s), Some(e)) => (s, e),
            (Some(p), Some(s), Some(e)) => (s.min(p), e.max(p)),
            _ => anyhow::bail!(
                "pose event '{}' in '{name}' needs either 'phase' or 'start_phase'+'end_phase'",
                ev.tag
            ),
        };
        let r = clip_phase_range(bank, &ev.clip, lo, hi)?;
        let entry = event_tags.entry(ev.tag.clone()).or_default();
        for s in r {
            if in_db[s] {
                entry.push(s);
            }
        }
    }
    for list in event_tags.values_mut() {
        list.sort_unstable();
        list.dedup();
    }

    Ok(CompiledAnnotations {
        blocked,
        cost_biases,
        min_cost_bias,
        event_tags,
    })
}

impl MotionBank {
    pub fn databases(&self) -> impl Iterator<Item = (DatabaseId, &str, usize)> {
        self.pose_search
            .iter()
            .flat_map(|s| &s.databases)
            .map(|d| (d.id, d.name.as_str(), d.samples.len()))
    }
    pub fn database_name(&self, id: DatabaseId) -> Option<&str> {
        let db = self.pose_search.as_ref()?.databases.get(id.slot)?;
        (db.id == id).then_some(&db.name)
    }
    /// Resolve names once. Candidate ties always use authored database order.
    pub fn database_set(&self, names: &[&str]) -> Result<DatabaseSet> {
        let databases = self
            .pose_search
            .as_ref()
            .map_or(&[][..], |index| index.databases.as_slice());
        DatabaseSet::resolve(databases, names.iter().copied())
    }
    /// Explicit selections override the authored chooser. None releases the
    /// override for the next MotionMatch update, or restores all databases.
    pub fn set_databases(&self, actor: &mut UafInstance, set: Option<&DatabaseSet>) -> Result<()> {
        ensure!(
            set.is_none_or(|s| self.database_name(s.0[0]).is_some()),
            "foreign pose database selection"
        );
        if actor.databases.as_ref() != set {
            if set.is_none()
                && self
                    .pose_search
                    .as_ref()
                    .is_some_and(|index| index.chooser.is_some())
            {
                // Release the override now, but compare the next automatic
                // result to the previous effective set, not a transient None.
                actor.chooser_databases = actor.databases.take();
            } else {
                actor.databases_changed |= active_set(actor) != set;
                actor.databases = set.cloned();
                actor.chooser_databases = None;
            }
        }
        Ok(())
    }
    pub(crate) fn database_is_current(&self, actor: &UafInstance) -> bool {
        let Some(id) = actor.decision.database else {
            return false;
        };
        self.database_name(id).is_some() && selected(actor, id)
    }
}

fn active_set(actor: &UafInstance) -> Option<&DatabaseSet> {
    actor
        .databases
        .as_ref()
        .or(actor.chooser_databases.as_ref())
}

pub(super) fn selected(actor: &UafInstance, id: DatabaseId) -> bool {
    active_set(actor).is_none_or(|s| s.0.contains(&id))
}
