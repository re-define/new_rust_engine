//! Compiled UAF Module (`UUAFSystem`), per-actor `UafModuleInstance` (`FAnimNextModuleInstance`),
//! `ModuleEventTickFunction` (`FModuleEventTickFunction`), and cross-module topological scheduler.

use super::{
    DependencyTarget, EventDependencyOrdering, ModuleActionEvent, ModuleEventDependency,
    ModuleEventKind, ModuleInitMethod, ModuleInitState, ModuleVariableContainer,
    ModuleVariableLayout, ScriptEventPhase, SystemDependency, TaskRunLocation, TickGroup,
    TraitEvent, VariableHandle, VariableSpec, VariableValue,
};
use anyhow::{Context, Result, ensure};
use engine_core::EntityId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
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
    id: u64,
    name: Arc<str>,
    events: Vec<CompiledModuleEvent>,
    by_name: HashMap<Arc<str>, usize>,
    variables: ModuleVariableLayout,
    has_initialize: bool,
    has_wt_bindings: bool,
}

impl UafModule {
    /// Standard UE6-aligned character animation module:
    /// - `ExecuteBindings_GT` (game-thread proxy/input binding snapshot)
    /// - `Initialize` + `ExecuteBindings_WT` (bound to first user event)
    /// - `PrePhysics` (`After("CharacterQueries")`, `Before("PhysicsSimulation")`):
    ///   graph Update/Evaluate + bone kinematic/motor targets
    /// - `PostPhysics` (`After("PhysicsWriteback")`, `Before("BoneSockets")`):
    ///   physical pose blending, `Published` history update, and `EndTick`
    pub fn default_character() -> Self {
        Self::compile(UafModuleSpec {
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
        })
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
    ///    (which runs `Initialize` and `ExecuteBindings_WT`) and `last_user_event` (which runs `EndTick`).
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
        for ev in spec.events {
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
            "UAF module '{name}' must declare at least one user event"
        );

        // Validate dependencies and build intra-module topological edges.
        let n = raw_events.len();
        let mut adj = vec![Vec::<usize>::new(); n];
        let mut indegree = vec![0usize; n];
        let mut per_event_deps = vec![Vec::<ModuleEventDependency>::new(); n];
        for dep in spec.dependencies {
            let &ev_idx = seen.get(dep.event_name.as_ref()).with_context(|| {
                format!("dependency references unknown event '{}'", dep.event_name)
            })?;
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
            "cycle detected in UAF module '{name}' event dependencies"
        );

        let mut events = Vec::with_capacity(n);
        let mut by_name = HashMap::with_capacity(n);
        let mut first_user_idx = None;
        let mut last_user_idx = None;
        for (pos, raw_idx) in ordered.into_iter().enumerate() {
            let kind = raw_events[raw_idx].0.clone();
            let is_user = kind.is_user_event();
            if is_user {
                if first_user_idx.is_none() {
                    first_user_idx = Some(pos);
                }
                last_user_idx = Some(pos);
            }
            by_name.insert(Arc::from(kind.name()), pos);
            events.push(CompiledModuleEvent {
                kind,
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
            id,
            name,
            events,
            by_name,
            variables,
            has_initialize: spec.has_initialize,
            has_wt_bindings: need_wt,
        })
    }

    pub fn id(&self) -> u64 {
        self.id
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

    pub fn has_initialize(&self) -> bool {
        self.has_initialize
    }

    pub fn has_wt_bindings(&self) -> bool {
        self.has_wt_bindings
    }
}

/// One-shot callback queued onto a module event (`FUniqueSystemTask`).
pub type ModuleTask = Box<dyn FnOnce(&mut ModuleTaskContext<'_>) + Send + Sync>;

/// Read/write context exposed to queued tasks and event callbacks (`FModuleTaskContext`).
pub struct ModuleTaskContext<'a> {
    pub entity: EntityId,
    pub event_name: &'a str,
    pub tick_group: TickGroup,
    pub dt: f32,
    pub layout: &'a ModuleVariableLayout,
    pub variables: &'a mut ModuleVariableContainer,
    pub input_events: &'a mut Vec<TraitEvent>,
    pub output_events: &'a mut Vec<TraitEvent>,
    pub actions: &'a mut Vec<ModuleActionEvent>,
}

impl ModuleTaskContext<'_> {
    pub fn queue_output_event(&mut self, event: TraitEvent) {
        self.output_events.push(event);
    }

    pub fn queue_action(&mut self, action: ModuleActionEvent) {
        self.actions.push(action);
    }

    pub fn get_var(&self, handle: VariableHandle) -> Option<&VariableValue> {
        self.variables.get(handle)
    }

    pub fn set_var(&mut self, handle: VariableHandle, value: VariableValue) -> Result<()> {
        self.variables.set_working(self.layout, handle, value)
    }
}

/// Bidirectional record of a cross-module tick dependency (`FModuleEventTickFunction` system edges).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CrossModuleDependency {
    pub other_entity: EntityId,
    pub other_event: Arc<str>,
    pub kind: SystemDependency,
}

/// Per-instance runtime tick function for one compiled module event (`FModuleEventTickFunction`).
pub struct ModuleEventTickFunction {
    pub event_index: usize,
    pub enabled: bool,
    pub pre_execute_tasks: VecDeque<ModuleTask>,
    pub post_execute_tasks: VecDeque<ModuleTask>,
    pub system_dependencies: Vec<CrossModuleDependency>,
    pub run_count: u64,
}

impl Clone for ModuleEventTickFunction {
    fn clone(&self) -> Self {
        Self {
            event_index: self.event_index,
            enabled: self.enabled,
            pre_execute_tasks: VecDeque::new(),
            post_execute_tasks: VecDeque::new(),
            system_dependencies: self.system_dependencies.clone(),
            run_count: self.run_count,
        }
    }
}

impl std::fmt::Debug for ModuleEventTickFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleEventTickFunction")
            .field("event_index", &self.event_index)
            .field("enabled", &self.enabled)
            .field("pre_tasks", &self.pre_execute_tasks.len())
            .field("post_tasks", &self.post_execute_tasks.len())
            .field("system_dependencies", &self.system_dependencies.len())
            .field("run_count", &self.run_count)
            .finish()
    }
}

/// Per-actor runtime UAF module instance (`FAnimNextModuleInstance`).
pub struct UafModuleInstance {
    entity: EntityId,
    module: Arc<UafModule>,
    init_method: ModuleInitMethod,
    init_state: ModuleInitState,
    enabled: bool,
    variables: ModuleVariableContainer,
    tick_functions: Vec<ModuleEventTickFunction>,
    input_events: Vec<TraitEvent>,
    output_events: Vec<TraitEvent>,
    pending_actions: Vec<ModuleActionEvent>,
    deferred_main_thread_actions: Vec<ModuleActionEvent>,
    frame_trace: Vec<Arc<str>>,
}

impl Clone for UafModuleInstance {
    fn clone(&self) -> Self {
        Self {
            entity: self.entity,
            module: self.module.clone(),
            init_method: self.init_method,
            init_state: self.init_state,
            enabled: self.enabled,
            variables: self.variables.clone(),
            tick_functions: self.tick_functions.clone(),
            input_events: self.input_events.clone(),
            output_events: self.output_events.clone(),
            pending_actions: Vec::new(),
            deferred_main_thread_actions: Vec::new(),
            frame_trace: self.frame_trace.clone(),
        }
    }
}

impl std::fmt::Debug for UafModuleInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UafModuleInstance")
            .field("entity", &self.entity)
            .field("module", &self.module.name())
            .field("init_state", &self.init_state)
            .field("enabled", &self.enabled)
            .field("input_events", &self.input_events.len())
            .field("output_events", &self.output_events.len())
            .field(
                "deferred_main_thread_actions",
                &self.deferred_main_thread_actions.len(),
            )
            .finish()
    }
}

impl UafModuleInstance {
    pub fn new(entity: EntityId, module: Arc<UafModule>, init_method: ModuleInitMethod) -> Self {
        let mut instance = Self {
            entity,
            variables: ModuleVariableContainer::new(module.variables()),
            tick_functions: Vec::new(),
            module,
            init_method,
            init_state: ModuleInitState::NotInitialized,
            enabled: true,
            input_events: Vec::new(),
            output_events: Vec::new(),
            pending_actions: Vec::new(),
            deferred_main_thread_actions: Vec::new(),
            frame_trace: Vec::new(),
        };
        instance.initialize();
        instance
    }

    /// Initializes tick functions and transitions through UE6 `EInitState`:
    /// `NotInitialized -> CreatingTasks -> BindingTasks -> FirstUpdate`.
    pub fn initialize(&mut self) {
        self.init_state = ModuleInitState::CreatingTasks;
        self.tick_functions.clear();
        self.tick_functions.reserve(self.module.events().len());
        for (i, _) in self.module.events().iter().enumerate() {
            self.tick_functions.push(ModuleEventTickFunction {
                event_index: i,
                enabled: true,
                pre_execute_tasks: VecDeque::new(),
                post_execute_tasks: VecDeque::new(),
                system_dependencies: Vec::new(),
                run_count: 0,
            });
        }
        self.init_state = ModuleInitState::BindingTasks;
        self.init_state = ModuleInitState::FirstUpdate;
        self.enabled = self.init_method != ModuleInitMethod::None;
    }

    pub fn entity(&self) -> EntityId {
        self.entity
    }

    pub fn module(&self) -> &Arc<UafModule> {
        &self.module
    }

    pub fn init_state(&self) -> ModuleInitState {
        self.init_state
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn variables(&self) -> &ModuleVariableContainer {
        &self.variables
    }

    pub fn variables_mut(&mut self) -> &mut ModuleVariableContainer {
        &mut self.variables
    }

    pub fn set_input_variable(
        &mut self,
        handle: VariableHandle,
        value: VariableValue,
    ) -> Result<()> {
        self.variables
            .set_input(self.module.variables(), handle, value)
    }

    pub fn set_variable_override(
        &mut self,
        handle: VariableHandle,
        value: VariableValue,
    ) -> Result<()> {
        self.variables
            .set_override(self.module.variables(), handle, value)
    }

    pub fn queue_input_trait_event(&mut self, event: TraitEvent) {
        self.input_events.push(event);
    }

    pub fn queue_output_trait_event(&mut self, event: TraitEvent) {
        self.output_events.push(event);
    }

    pub fn queue_action(&mut self, action: ModuleActionEvent) {
        self.pending_actions.push(action);
    }

    pub fn input_events(&self) -> &[TraitEvent] {
        &self.input_events
    }

    pub fn output_events(&self) -> &[TraitEvent] {
        &self.output_events
    }

    pub fn tick_functions(&self) -> &[ModuleEventTickFunction] {
        &self.tick_functions
    }

    /// Names of module events executed during the current frame (cleared on `begin_frame`).
    pub fn frame_trace(&self) -> &[Arc<str>] {
        &self.frame_trace
    }

    pub fn begin_frame(&mut self) {
        self.frame_trace.clear();
    }

    /// Queues a one-shot task to run before or after a named module event
    /// (`FAnimNextModuleInstance::QueueTask`).
    pub fn queue_task(
        &mut self,
        event_name: &str,
        location: TaskRunLocation,
        task: ModuleTask,
    ) -> Result<()> {
        let index = self
            .module
            .event_index(event_name)
            .with_context(|| format!("unknown module event '{event_name}'"))?;
        let tf = &mut self.tick_functions[index];
        match location {
            TaskRunLocation::Before => tf.pre_execute_tasks.push_back(task),
            TaskRunLocation::After => tf.post_execute_tasks.push_back(task),
        }
        Ok(())
    }

    pub fn add_system_dependency(
        &mut self,
        event_name: &str,
        other_entity: EntityId,
        other_event: impl Into<Arc<str>>,
        kind: SystemDependency,
    ) -> Result<()> {
        let index = self
            .module
            .event_index(event_name)
            .with_context(|| format!("unknown module event '{event_name}'"))?;
        let dep = CrossModuleDependency {
            other_entity,
            other_event: other_event.into(),
            kind,
        };
        let list = &mut self.tick_functions[index].system_dependencies;
        if !list.contains(&dep) {
            list.push(dep);
        }
        Ok(())
    }

    pub fn remove_system_dependency(
        &mut self,
        event_name: &str,
        other_entity: EntityId,
        other_event: &str,
    ) {
        if let Some(index) = self.module.event_index(event_name) {
            self.tick_functions[index].system_dependencies.retain(|d| {
                !(d.other_entity == other_entity && d.other_event.as_ref() == other_event)
            });
        }
    }

    /// Executes all enabled events in `tick_group` matching `phase` (e.g. `ScriptEventPhase::PreExecute`
    /// on the game thread before dispatching worker jobs, followed by `ScriptEventPhase::Execute` on workers).
    pub fn run_tick_group_phase(
        &mut self,
        tick_group: TickGroup,
        phase: ScriptEventPhase,
        dt: f32,
        mut handler: impl FnMut(&str, &mut ModuleTaskContext<'_>),
    ) -> usize {
        if !self.enabled {
            return 0;
        }
        let mut ran = 0;
        let event_count = self.module.events().len();
        for idx in 0..event_count {
            let compiled = self.module.events()[idx].clone();
            if compiled.kind.tick_group() != tick_group
                || compiled.kind.phase() != phase
                || !self.tick_functions[idx].enabled
            {
                continue;
            }
            self.execute_event_index(idx, &compiled, tick_group, dt, &mut handler);
            ran += 1;
        }
        ran
    }

    /// Executes all enabled events belonging to `tick_group` in compiled linear order.
    /// Mirrors `FModuleEventTickFunction::ExecuteTick`:
    /// 1. Drains `PreExecuteTasks`;
    /// 2. If `ExecuteBindings_GT`, runs binding capture hook;
    /// 3. If `first_user_event`, runs `Initialize` (once on `FirstUpdate`) and `ExecuteBindings_WT`;
    /// 4. Runs the event handler itself;
    /// 5. Drains `PostExecuteTasks`;
    /// 6. If `last_user_event`, runs `EndTick`.
    pub fn run_tick_group(
        &mut self,
        tick_group: TickGroup,
        dt: f32,
        mut handler: impl FnMut(&str, &mut ModuleTaskContext<'_>),
    ) -> usize {
        if !self.enabled {
            return 0;
        }
        let mut ran = 0;
        let event_count = self.module.events().len();
        for idx in 0..event_count {
            let compiled = self.module.events()[idx].clone();
            if compiled.kind.tick_group() != tick_group || !self.tick_functions[idx].enabled {
                continue;
            }
            self.execute_event_index(idx, &compiled, tick_group, dt, &mut handler);
            ran += 1;
        }
        ran
    }

    fn execute_event_index(
        &mut self,
        idx: usize,
        compiled: &CompiledModuleEvent,
        tick_group: TickGroup,
        dt: f32,
        handler: &mut impl FnMut(&str, &mut ModuleTaskContext<'_>),
    ) {
        let event_name: Arc<str> = compiled.kind.name().into();
        let pre_tasks: Vec<ModuleTask> = self.tick_functions[idx]
            .pre_execute_tasks
            .drain(..)
            .collect();
        for task in pre_tasks {
            let mut ctx = self.make_context(&event_name, tick_group, dt);
            task(&mut ctx);
        }

        if compiled.is_first_user_event {
            if compiled.runs_initialize && self.init_state == ModuleInitState::FirstUpdate {
                self.frame_trace
                    .push(Arc::from(ModuleEventKind::INITIALIZE));
                let mut ctx = self.make_context(ModuleEventKind::INITIALIZE, tick_group, dt);
                handler(ModuleEventKind::INITIALIZE, &mut ctx);
            }
            if compiled.runs_wt_bindings {
                self.variables.apply_staged_bindings();
                self.frame_trace
                    .push(Arc::from(ModuleEventKind::EXECUTE_BINDINGS_WT));
                let mut ctx =
                    self.make_context(ModuleEventKind::EXECUTE_BINDINGS_WT, tick_group, dt);
                handler(ModuleEventKind::EXECUTE_BINDINGS_WT, &mut ctx);
            }
        }

        self.frame_trace.push(event_name.clone());
        {
            let mut ctx = self.make_context(&event_name, tick_group, dt);
            handler(&event_name, &mut ctx);
        }

        let post_tasks: Vec<ModuleTask> = self.tick_functions[idx]
            .post_execute_tasks
            .drain(..)
            .collect();
        for task in post_tasks {
            let mut ctx = self.make_context(&event_name, tick_group, dt);
            task(&mut ctx);
        }

        self.tick_functions[idx].run_count += 1;

        if compiled.is_last_user_event {
            self.end_tick();
        }
    }

    fn make_context<'a>(
        &'a mut self,
        event_name: &'a str,
        tick_group: TickGroup,
        dt: f32,
    ) -> ModuleTaskContext<'a> {
        ModuleTaskContext {
            entity: self.entity,
            event_name,
            tick_group,
            dt,
            layout: self.module.variables(),
            variables: &mut self.variables,
            input_events: &mut self.input_events,
            output_events: &mut self.output_events,
            actions: &mut self.pending_actions,
        }
    }

    /// Mirrors `FModuleEventTickFunction::EndTick`:
    /// - Decrements lifetimes of `input_events` and purges expired/consumed events;
    /// - Executes thread-safe `ModuleActionEvent`s immediately and defers non-thread-safe
    ///   actions to `deferred_main_thread_actions`;
    /// - Clears `output_events` after dispatch;
    /// - Publishes `Output`-scoped variables (`OutputVariableContext::publish`);
    /// - Completes `FirstUpdate -> Initialized` (and disables if `InitializeAndPause`).
    pub fn end_tick(&mut self) {
        self.input_events.retain_mut(|ev| {
            if !ev.valid {
                return false;
            }
            !ev.lifetime.decrement()
        });

        for mut action in self.pending_actions.drain(..) {
            if action.thread_safe {
                action.execute();
            } else {
                self.deferred_main_thread_actions.push(action);
            }
        }

        // Output events live for one module tick (mirrors `OutputEventList.Reset()`).
        self.output_events.clear();

        if self.init_state == ModuleInitState::FirstUpdate {
            self.init_state = ModuleInitState::Initialized;
            if self.init_method == ModuleInitMethod::InitializeAndPause {
                self.enabled = false;
            }
        }

        self.variables.publish_outputs(self.module.variables());
    }

    /// Executes all non-thread-safe `ModuleActionEvent`s queued during `EndTick` on the game thread.
    pub fn flush_main_thread_actions(&mut self) -> usize {
        let mut count = 0;
        for mut action in self.deferred_main_thread_actions.drain(..) {
            if action.execute() {
                count += 1;
            }
        }
        count
    }

    pub fn pending_main_thread_actions(&self) -> usize {
        self.deferred_main_thread_actions.len()
    }
}

/// One scheduled execution unit across a batch of `UafModuleInstance`s for a `TickGroup`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledModuleEvent {
    pub entity: EntityId,
    pub event_name: Arc<str>,
    pub is_game_thread_task: bool,
}

/// Compiles cross-actor `SystemDependency` edges (`Prerequisite` / `Subsequent`) and intra-module
/// event order into deterministic topological waves for parallel/serial dispatch in a `TickGroup`.
pub fn schedule_module_waves(
    instances: &[&UafModuleInstance],
    tick_group: TickGroup,
) -> Result<Vec<Vec<ScheduledModuleEvent>>> {
    let mut nodes: Vec<(EntityId, usize, Arc<str>, bool)> = Vec::new();
    let mut lookup: HashMap<(EntityId, Arc<str>), usize> = HashMap::new();
    for inst in instances {
        if !inst.is_enabled() {
            continue;
        }
        for (idx, ev) in inst.module().events().iter().enumerate() {
            if ev.kind.tick_group() != tick_group || !inst.tick_functions()[idx].enabled {
                continue;
            }
            let name: Arc<str> = ev.kind.name().into();
            let id = nodes.len();
            lookup.insert((inst.entity(), name.clone()), id);
            nodes.push((inst.entity(), idx, name, ev.kind.is_game_thread_task()));
        }
    }
    let n = nodes.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut adj = vec![Vec::<usize>::new(); n];
    let mut indegree = vec![0usize; n];
    let mut add_edge = |from: usize, to: usize| {
        if from != to && !adj[from].contains(&to) {
            adj[from].push(to);
            indegree[to] += 1;
        }
    };

    for inst in instances {
        if !inst.is_enabled() {
            continue;
        }
        let mut prev_in_group: Option<usize> = None;
        for (idx, ev) in inst.module().events().iter().enumerate() {
            if ev.kind.tick_group() != tick_group || !inst.tick_functions()[idx].enabled {
                continue;
            }
            let current = lookup[&(inst.entity(), Arc::from(ev.kind.name()))];
            // Preserve linear event chain inside each module instance.
            if let Some(prev) = prev_in_group {
                add_edge(prev, current);
            }
            prev_in_group = Some(current);

            // Wire cross-module dependencies (`AddSystemTickDependency`).
            for dep in &inst.tick_functions()[idx].system_dependencies {
                if let Some(&other) = lookup.get(&(dep.other_entity, dep.other_event.clone())) {
                    match dep.kind {
                        SystemDependency::Prerequisite => add_edge(other, current),
                        SystemDependency::Subsequent => add_edge(current, other),
                    }
                }
            }
            // Wire statically declared cross-module dependencies in the module asset.
            for dep in &ev.dependencies {
                if let DependencyTarget::ModuleEvent {
                    entity: Some(other_entity),
                    event,
                } = &dep.target
                    && let Some(&other) = lookup.get(&(*other_entity, event.clone()))
                {
                    match dep.ordering {
                        EventDependencyOrdering::Before => add_edge(other, current),
                        EventDependencyOrdering::After => add_edge(current, other),
                    }
                }
            }
        }
    }

    let mut waves = Vec::new();
    let mut ready: Vec<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    let mut visited = 0;
    while !ready.is_empty() {
        ready.sort_by_key(|&i| (nodes[i].0.index, nodes[i].0.generation, nodes[i].1));
        let wave_indices = std::mem::take(&mut ready);
        let mut wave = Vec::with_capacity(wave_indices.len());
        for i in wave_indices {
            visited += 1;
            wave.push(ScheduledModuleEvent {
                entity: nodes[i].0,
                event_name: nodes[i].2.clone(),
                is_game_thread_task: nodes[i].3,
            });
            for &next in &adj[i] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    ready.push(next);
                }
            }
        }
        waves.push(wave);
    }
    ensure!(
        visited == n,
        "cycle detected across UAF module instances in tick group {tick_group:?}"
    );
    Ok(waves)
}
