//! Compile named database sets alongside the index they are valid for.
//! Runtime selection uses the same actor predicates as a graph chooser.
use super::{Context, DatabaseSet, Deserialize, Result, UafInstance, database::Database, ensure};
use crate::{ChooserRow, ChooserTable, UafEvalContext, chooser::ActorFilter};

pub(super) type Table = ChooserTable<DatabaseSet, ActorFilter>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    rows: Vec<Row>,
    fallback: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    filters: Vec<ActorFilter>,
    databases: Vec<String>,
    #[serde(default)]
    priority: i32,
}

impl Spec {
    pub(super) fn compile(self, databases: &[Database]) -> Result<Box<Table>> {
        ensure!(!self.rows.is_empty(), "empty database_chooser rows");
        let resolve =
            |names: &[String]| DatabaseSet::resolve(databases, names.iter().map(String::as_str));
        let mut table = Table::default();
        for (i, row) in self.rows.into_iter().enumerate() {
            ensure!(
                !row.filters.is_empty(),
                "database_chooser.rows[{i}] needs filters; use fallback for the default"
            );
            for (j, filter) in row.filters.iter().enumerate() {
                filter
                    .validate()
                    .with_context(|| format!("database_chooser.rows[{i}].filters[{j}]"))?;
            }
            table.add_row(ChooserRow {
                columns: row.filters,
                priority: row.priority,
                weight: 1.,
                output: resolve(&row.databases)
                    .with_context(|| format!("database_chooser.rows[{i}].databases"))?,
            });
        }
        if let Some(names) = self.fallback {
            table = table.with_fallback(resolve(&names).context("database_chooser.fallback")?);
        }
        Ok(Box::new(table))
    }
}

impl UafInstance {
    /// Run before the search cooldown (also on the clock-only path). A
    /// reload invalidates old handles even when names and slots coincide.
    pub(crate) fn refresh_database_selection(&mut self, ctx: &UafEvalContext) {
        let Some(index) = ctx.bank.pose_search.as_deref() else {
            // A switch to a legacy bank retires both selectors. Steady
            // legacy playback performs no chooser work and writes no state.
            if self.databases.is_some()
                || self.chooser_databases.is_some()
                || self.decision.database.is_some()
                || self.databases_changed
            {
                self.databases = None;
                self.chooser_databases = None;
                self.decision.database = None;
                self.databases_changed = false;
            }
            return;
        };
        if self
            .databases
            .as_ref()
            .is_some_and(|set| ctx.bank.database_name(set.ids()[0]).is_none())
        {
            self.databases = None;
            self.databases_changed = true;
        }
        if self
            .decision
            .database
            .is_some_and(|id| ctx.bank.database_name(id).is_none())
        {
            self.decision.database = None;
            self.databases_changed = true;
        }
        let next = index
            .chooser
            .as_deref()
            .filter(|_| self.databases.is_none())
            .and_then(|table| table.first_matching(|f| f.matches(ctx, &self.gameplay_tags)));
        if self.chooser_databases.as_ref() != next {
            self.chooser_databases = next.cloned();
            self.databases_changed = true;
        }
    }
}
