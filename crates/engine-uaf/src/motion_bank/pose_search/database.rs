//! Database membership and preference are orthogonal to feature layout.
use super::*;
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    name: String,
    clips: Vec<String>,
    #[serde(default)]
    bias: f32,
}
pub(super) struct Database {
    pub id: DatabaseId,
    pub name: String,
    pub bias: f32,
    pub samples: Vec<usize>,
}

pub(super) fn compile(bank: &MotionBank, specs: Option<Vec<Spec>>) -> Result<Vec<Database>> {
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let specs = specs.unwrap_or_else(|| {
        vec![Spec {
            name: "default".into(),
            clips: vec!["*".into()],
            bias: 0.,
        }]
    });
    ensure!(!specs.is_empty(), "no pose databases configured");
    let mut databases = Vec::<Database>::with_capacity(specs.len());
    for (slot, spec) in specs.into_iter().enumerate() {
        let name = spec.name;
        ensure!(
            !name.trim().is_empty() && !databases.iter().any(|d| d.name == name),
            "invalid or duplicate pose database '{name}'"
        );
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
        databases.push(Database {
            id: DatabaseId { generation, slot },
            name,
            bias: spec.bias,
            samples,
        });
    }
    Ok(databases)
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
        ensure!(!names.is_empty(), "empty database selection");
        let mut ids = Vec::with_capacity(names.len());
        for name in names {
            let id = self
                .databases()
                .find(|(_, n, _)| n == name)
                .with_context(|| format!("unknown pose database '{name}'"))?
                .0;
            ids.push(id);
        }
        ids.sort_unstable_by_key(|d| d.slot);
        ids.dedup();
        Ok(DatabaseSet(ids.into()))
    }
    /// None restores the full set. Applying the same set again is idempotent.
    pub fn set_databases(&self, actor: &mut UafInstance, set: Option<&DatabaseSet>) -> Result<()> {
        ensure!(
            set.is_none_or(|s| self.database_name(s.0[0]).is_some()),
            "foreign pose database selection"
        );
        if actor.databases.as_ref() != set {
            actor.databases = set.cloned();
            actor.databases_changed = true;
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

pub(super) fn selected(actor: &UafInstance, id: DatabaseId) -> bool {
    actor.databases.as_ref().is_none_or(|s| s.0.contains(&id))
}
