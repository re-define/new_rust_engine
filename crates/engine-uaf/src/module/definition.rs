//! Compiled UAF Module (`UUAFSystem`) authoring specs, validation, and event linearization.

use super::{
    DependencyTarget, EventDependencyOrdering, ModuleEventDependency, ModuleEventKind,
    ModuleVariableLayout, TickGroup, VariableSpec,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Authoring descriptor for a user-authored event in a `UafModule`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserEventSpec {
    pub name: String,
    #[serde(default)]
    pub tick_group: TickGroup,
    #[serde(default)]
    pub end_tick_group: Option<TickGroup>,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub is_game_thread_task: bool,
}

/// Authoring specification of a UAF Module (`UUAFSystem`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UafModuleSpec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub has_initialize: bool,
    #[serde(default)]
    pub has_gt_bindings: bool,
    #[serde(default)]
    pub has_wt_bindings: bool,
    #[serde(default)]
    pub events: Vec<UserEventSpec>,
    #[serde(default)]
    pub dependencies: Vec<ModuleEventDependency>,
    #[serde(default)]
    pub variables: BTreeMap<String, VariableSpec>,
}

/// Immutable compiled task entry in a `UafModule` (blueprint for `FModuleEventTickFunction`).
#[derive(Clone, Debug)]
pub struct CompiledModuleEvent {
    pub kind: ModuleEventKind,
    /// Pre-allocated event name shared across ticks (zero per-frame `Arc<str>` allocation).
    pub name: Arc<str>,
    pub is_first_user_event: bool,
    pub is_last_user_event: bool,
    pub runs_initialize: bool,
    pub runs_wt_bindings: bool,
    /// Linear predecessor task index inside this module (`PrevTickFunction` chain).
    pub prev_task: Option<usize>,
    /// External dependencies attached to this event (`Before` / `After`).
    pub dependencies: Vec<ModuleEventDependency>,
}

/// Shared, immutable compiled UAF Module (`UUAFSystem`).
#[derive(Clone, Debug)]
pub struct UafModule {
    name: Arc<str>,
    events: Vec<CompiledModuleEvent>,
    by_name: HashMap<Arc<str>, usize>,
    variables: ModuleVariableLayout,
}

impl UafModuleSpec {
    /// Standard UE6-aligned character animation module:
    /// - `ExecuteBindings_GT` (game-thread proxy/input binding snapshot)
    /// - `ExecuteBindings_WT` + `Initialize` (bound to first user event)
    /// - `PrePhysics` (`After("CharacterQueries")`, `Before("PhysicsSimulation")`):
    ///   graph Update/Evaluate + bone kinematic/motor targets
    /// - `PostPhysics` (`After("PhysicsWriteback")`, `Before("BoneSockets")`):
    ///   physical pose blending, `Published` history update, and `EndTick`
    pub fn default_character() -> Self {
        Self {
            name: "DefaultCharacterUAF".into(),
            has_initialize: true,
            has_gt_bindings: true,
            has_wt_bindings: true,
            events: vec![
                UserEventSpec {
                    name: ModuleEventKind::PRE_PHYSICS.into(),
                    tick_group: TickGroup::PrePhysics,
                    end_tick_group: Some(TickGroup::PrePhysics),
                    sort_order: 0,
                    is_game_thread_task: false,
                },
                UserEventSpec {
                    name: ModuleEventKind::POST_PHYSICS.into(),
                    tick_group: TickGroup::PostPhysics,
                    end_tick_group: Some(TickGroup::PostPhysics),
                    sort_order: 0,
                    is_game_thread_task: false,
                },
            ],
            dependencies: vec![
                ModuleEventDependency::world_system(
                    ModuleEventKind::EXECUTE_BINDINGS_GT,
                    EventDependencyOrdering::Before,
                    "CharacterQueries",
                ),
                ModuleEventDependency::world_system(
                    ModuleEventKind::PRE_PHYSICS,
                    EventDependencyOrdering::Before,
                    "CharacterQueries",
                ),
                ModuleEventDependency::world_system(
                    ModuleEventKind::PRE_PHYSICS,
                    EventDependencyOrdering::After,
                    "PhysicsSimulation",
                ),
                ModuleEventDependency::world_system(
                    ModuleEventKind::POST_PHYSICS,
                    EventDependencyOrdering::Before,
                    "PhysicsSimulation",
                ),
                ModuleEventDependency::world_system(
                    ModuleEventKind::POST_PHYSICS,
                    EventDependencyOrdering::After,
                    "BoneSockets",
                ),
            ],
            variables: BTreeMap::new(),
        }
    }
}

impl UafModule {
    pub fn default_character() -> Self {
        Self::compile(UafModuleSpec::default_character())
            .expect("default character UAF module is valid")
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let spec: UafModuleSpec = serde_json::from_slice(bytes).context("parse UAF module spec")?;
        Self::compile(spec)
    }

    /// Compiles and linearizes a `UafModule` following UE6 `AnimNextModuleInstance::Initialize`:
    /// 1. Injects synthetic `ExecuteBindings_GT` / `ExecuteBindings_WT` when bindings exist;
    /// 2. Sorts task events by `(ScriptEventPhase, TickGroup, sort_order, declaration_index)`
    ///    while honoring intra-module `ModuleEvent` dependencies via topological sort;
    /// 3. Links the linear prerequisite chain (`prev_task`) and marks `first_user_event`
    ///    (which runs `ExecuteBindings_WT` before `Initialize`) and `last_user_event` (which runs `EndTick`).
    pub fn compile(spec: UafModuleSpec) -> Result<Self> {
        static NEXT_MODULE_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_MODULE_ID.fetch_add(1, Ordering::Relaxed);
        let name: Arc<str> = if spec.name.trim().is_empty() {
            format!("UafModule#{id}").into()
        } else {
            spec.name.into()
        };
        let variables = ModuleVariableLayout::compile(id, spec.variables)?;
        let need_gt = spec.has_gt_bindings || variables.has_input_bindings();
        let need_wt = spec.has_wt_bindings || variables.has_input_bindings();

        let (raw_events, seen) = collect_raw_events(&name, need_gt, spec.events)?;
        let (ordered, mut per_event_deps) =
            linearize_events(&name, &raw_events, &seen, spec.dependencies)?;

        let n = raw_events.len();
        let mut events = Vec::with_capacity(n);
        let mut by_name = HashMap::with_capacity(n);
        let mut first_user_idx = None;
        let mut last_user_idx = None;
        for (pos, raw_idx) in ordered.into_iter().enumerate() {
            let kind = raw_events[raw_idx].0.clone();
            if kind.is_user_event() {
                if first_user_idx.is_none() {
                    first_user_idx = Some(pos);
                }
                last_user_idx = Some(pos);
            }
            let event_name: Arc<str> = Arc::from(kind.name());
            by_name.insert(Arc::clone(&event_name), pos);
            events.push(CompiledModuleEvent {
                kind,
                name: event_name,
                is_first_user_event: false,
                is_last_user_event: false,
                runs_initialize: false,
                runs_wt_bindings: false,
                prev_task: pos.checked_sub(1),
                dependencies: std::mem::take(&mut per_event_deps[raw_idx]),
            });
        }

        if let Some(first) = first_user_idx {
            events[first].is_first_user_event = true;
            events[first].runs_initialize = spec.has_initialize;
            events[first].runs_wt_bindings = need_wt;
        }
        if let Some(last) = last_user_idx {
            events[last].is_last_user_event = true;
        }

        Ok(Self {
            name,
            events,
            by_name,
            variables,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn events(&self) -> &[CompiledModuleEvent] {
        &self.events
    }

    pub fn event_index(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    pub fn variables(&self) -> &ModuleVariableLayout {
        &self.variables
    }
}

type RawModuleEvents = (Vec<(ModuleEventKind, usize)>, HashMap<Arc<str>, usize>);

fn collect_raw_events(
    module_name: &str,
    need_gt: bool,
    user_events: Vec<UserEventSpec>,
) -> Result<RawModuleEvents> {
    let mut raw_events: Vec<(ModuleEventKind, usize)> = Vec::new();
    let mut seen = HashMap::<Arc<str>, usize>::new();
    let mut push_event = |kind: ModuleEventKind| -> Result<()> {
        let event_name: Arc<str> = kind.name().into();
        ensure!(!event_name.trim().is_empty(), "empty module event name");
        ensure!(
            seen.insert(event_name.clone(), raw_events.len()).is_none(),
            "duplicate module event '{event_name}'"
        );
        raw_events.push((kind, raw_events.len()));
        Ok(())
    };

    if need_gt {
        push_event(ModuleEventKind::ExecuteBindingsGt)?;
    }
    for ev in user_events {
        ensure!(
            !matches!(
                ev.name.as_str(),
                ModuleEventKind::EXECUTE_BINDINGS_GT
                    | ModuleEventKind::EXECUTE_BINDINGS_WT
                    | ModuleEventKind::INITIALIZE
            ),
            "reserved synthetic event name '{}'",
            ev.name
        );
        let end_group = ev.end_tick_group.unwrap_or(ev.tick_group);
        ensure!(
            end_group >= ev.tick_group,
            "event '{}' end_tick_group ({end_group:?}) precedes tick_group ({:?})",
            ev.name,
            ev.tick_group
        );
        push_event(ModuleEventKind::UserEvent {
            name: ev.name.into(),
            tick_group: ev.tick_group,
            end_tick_group: end_group,
            sort_order: ev.sort_order,
            is_game_thread_task: ev.is_game_thread_task,
        })?;
    }
    ensure!(
        raw_events.iter().any(|(k, _)| k.is_user_event()),
        "UAF module '{module_name}' must declare at least one user event"
    );
    Ok((raw_events, seen))
}

fn linearize_events(
    module_name: &str,
    raw_events: &[(ModuleEventKind, usize)],
    seen: &HashMap<Arc<str>, usize>,
    dependencies: Vec<ModuleEventDependency>,
) -> Result<(Vec<usize>, Vec<Vec<ModuleEventDependency>>)> {
    let n = raw_events.len();
    let mut adj = vec![Vec::<usize>::new(); n];
    let mut indegree = vec![0usize; n];
    let mut per_event_deps = vec![Vec::<ModuleEventDependency>::new(); n];
    for dep in dependencies {
        let &ev_idx = seen
            .get(dep.event_name.as_ref())
            .with_context(|| format!("dependency references unknown event '{}'", dep.event_name))?;
        if let DependencyTarget::ModuleEvent {
            entity: None,
            event,
        } = &dep.target
        {
            let &other_idx = seen.get(event.as_ref()).with_context(|| {
                format!("intra-module dependency references unknown event '{event}'")
            })?;
            ensure!(
                ev_idx != other_idx,
                "self-dependency on module event '{}'",
                dep.event_name
            );
            let (earlier, later) = match dep.ordering {
                EventDependencyOrdering::Before => (other_idx, ev_idx),
                EventDependencyOrdering::After => (ev_idx, other_idx),
            };
            let from = &raw_events[earlier].0;
            let to = &raw_events[later].0;
            ensure!(
                (from.tick_group(), from.phase()) <= (to.tick_group(), to.phase()),
                "module '{module_name}' dependency '{}' -> '{}' reverses a tick group or binding phase",
                from.name(),
                to.name()
            );
            if !adj[earlier].contains(&later) {
                adj[earlier].push(later);
                indegree[later] += 1;
            }
        }
        per_event_deps[ev_idx].push(dep);
    }

    // Priority Kahn's topological sort keyed by UE6 linearization key:
    // (ScriptEventPhase, TickGroup, sort_order, declaration_order).
    let sort_key = |i: usize| {
        let (ref kind, decl) = raw_events[i];
        (kind.phase(), kind.tick_group(), kind.sort_order(), decl)
    };
    let mut ready: Vec<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    let mut ordered = Vec::with_capacity(n);
    while !ready.is_empty() {
        ready.sort_by_key(|&i| sort_key(i));
        let current = ready.remove(0);
        ordered.push(current);
        for &next in &adj[current] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                ready.push(next);
            }
        }
    }
    ensure!(
        ordered.len() == n,
        "cycle detected in UAF module '{module_name}' event dependencies"
    );
    Ok((ordered, per_event_deps))
}
