//! Per-actor runtime `UafModuleInstance` (`FAnimNextModuleInstance`),
//! `ModuleEventTickFunction` (`FModuleEventTickFunction`), and event execution.

use super::{
    CompiledModuleEvent, ModuleActionEvent, ModuleEventKind, ModuleInitMethod, ModuleInitState,
    ModuleVariableContainer, ModuleVariableLayout, ScriptEventPhase, SystemDependency,
    TaskRunLocation, TickGroup, TraitEvent, UafModule, VariableHandle, VariableValue,
};
use anyhow::{Context, Result, ensure};
use engine_core::EntityId;
use std::{collections::VecDeque, sync::Arc};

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
    pub fn queue_action(&mut self, action: ModuleActionEvent) {
        self.actions.push(action);
    }

    pub fn get_var(&self, handle: VariableHandle) -> Option<&VariableValue> {
        self.variables.get(handle)
    }

    pub fn set_var(&mut self, handle: VariableHandle, value: VariableValue) -> Result<()> {
        if handle.scope == super::VariableScope::Input {
            ensure!(
                self.event_name == ModuleEventKind::EXECUTE_BINDINGS_GT,
                "module inputs can only be captured on the game thread"
            );
            self.variables.set_input(self.layout, handle, value)
        } else {
            self.variables.set_working(self.layout, handle, value)
        }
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
    schedule_id: u64,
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
            schedule_id: next_schedule_id(),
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

fn next_schedule_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl UafModuleInstance {
    pub fn new(entity: EntityId, module: Arc<UafModule>, init_method: ModuleInitMethod) -> Self {
        let mut instance = Self {
            entity,
            schedule_id: 0,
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
        self.schedule_id = next_schedule_id();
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

    /// Identifies this instance and its current dependency set. Input, queued
    /// work and published variable changes do not invalidate a cached plan.
    pub fn schedule_id(&self) -> u64 {
        self.schedule_id
    }

    /// Pause or resume at a frame boundary without repeating Initialize.
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.schedule_id = next_schedule_id();
        }
    }

    pub fn variables(&self) -> &ModuleVariableContainer {
        &self.variables
    }

    pub fn set_input_variable(
        &mut self,
        handle: VariableHandle,
        value: VariableValue,
    ) -> Result<()> {
        self.variables
            .set_input(self.module.variables(), handle, value)
    }

    pub fn queue_input_trait_event(&mut self, event: TraitEvent) {
        self.input_events.push(event);
    }

    pub fn input_events(&self) -> &[TraitEvent] {
        &self.input_events
    }

    pub fn tick_functions(&self) -> &[ModuleEventTickFunction] {
        &self.tick_functions
    }

    /// Names of module events executed during the current frame (cleared on `begin_frame`).
    pub fn frame_trace(&self) -> &[Arc<str>] {
        &self.frame_trace
    }

    pub fn begin_frame(&mut self) {
        // Never carry deferred effects from a tick interrupted before EndTick.
        self.pending_actions.clear();
        self.output_events.clear();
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
            self.schedule_id = next_schedule_id();
        }
        Ok(())
    }

    /// Unlink a retired owner (including its generation) from every event.
    pub fn remove_system_dependencies(&mut self, owner: EntityId) {
        for tick in &mut self.tick_functions {
            let count = tick.system_dependencies.len();
            tick.system_dependencies
                .retain(|edge| edge.other_entity != owner);
            if count != tick.system_dependencies.len() {
                self.schedule_id = next_schedule_id();
            }
        }
    }

    /// Executes all enabled events in `tick_group` matching `phase` (e.g. `ScriptEventPhase::PreExecute`
    /// on the game thread before dispatching worker jobs, followed by `ScriptEventPhase::Execute` on workers).
    pub fn run_tick_group_phase(
        &mut self,
        tick_group: TickGroup,
        phase: ScriptEventPhase,
        dt: f32,
        handler: impl FnMut(&str, &mut ModuleTaskContext<'_>),
    ) -> usize {
        self.run_tick_group_filtered(tick_group, Some(phase), dt, handler)
    }

    /// Executes all enabled events belonging to `tick_group` in compiled linear order.
    /// Mirrors `FModuleEventTickFunction::ExecuteTick`:
    /// 1. Drains `PreExecuteTasks`;
    /// 2. If `ExecuteBindings_GT`, runs binding capture hook;
    /// 3. If `first_user_event`, runs `ExecuteBindings_WT` then `Initialize` (once on `FirstUpdate`);
    /// 4. Runs the event handler itself;
    /// 5. Drains `PostExecuteTasks`;
    /// 6. If `last_user_event`, runs `EndTick`.
    pub fn run_tick_group(
        &mut self,
        tick_group: TickGroup,
        dt: f32,
        handler: impl FnMut(&str, &mut ModuleTaskContext<'_>),
    ) -> usize {
        self.run_tick_group_filtered(tick_group, None, dt, handler)
    }

    fn run_tick_group_filtered(
        &mut self,
        tick_group: TickGroup,
        phase: Option<ScriptEventPhase>,
        dt: f32,
        mut handler: impl FnMut(&str, &mut ModuleTaskContext<'_>),
    ) -> usize {
        if !self.enabled {
            return 0;
        }
        // Clone the shared `Arc<UafModule>` handle once per tick so each event executes
        // by borrow without cloning `CompiledModuleEvent` or its dependency vectors.
        let module = Arc::clone(&self.module);
        let mut ran = 0;
        for (idx, compiled) in module.events().iter().enumerate() {
            if compiled.kind.tick_group() != tick_group
                || phase.is_some_and(|p| compiled.kind.phase() != p)
                || !self.tick_functions[idx].enabled
            {
                continue;
            }
            self.execute_event_index(idx, compiled, tick_group, dt, &mut |ctx| {
                handler(ctx.event_name, ctx);
                Ok(())
            })
            .expect("infallible module handler");
            ran += 1;
        }
        ran
    }

    /// Dispatch exactly one event from an already validated dependency wave.
    /// A replacement row cannot consume the previous instance's queued work.
    pub fn run_scheduled(
        &mut self,
        event: &super::ScheduledModuleEvent,
        dt: f32,
        mut handler: impl FnMut(&mut ModuleTaskContext<'_>) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.enabled && self.entity == event.entity && self.schedule_id == event.schedule_id,
            "stale module event '{}' for {:?}",
            event.event_name,
            event.entity
        );
        if event.index == 0 {
            self.begin_frame();
        }
        let module = Arc::clone(&self.module);
        let compiled = &module.events()[event.index];
        self.execute_event_index(
            event.index,
            compiled,
            compiled.kind.tick_group(),
            dt,
            &mut handler,
        )
        .with_context(|| {
            format!(
                "module '{}' event '{}' on {:?}",
                module.name(),
                event.event_name,
                self.entity
            )
        })
    }

    fn execute_event_index(
        &mut self,
        idx: usize,
        compiled: &CompiledModuleEvent,
        tick_group: TickGroup,
        dt: f32,
        handler: &mut impl FnMut(&mut ModuleTaskContext<'_>) -> Result<()>,
    ) -> Result<()> {
        static INIT_TRACE_NAME: std::sync::OnceLock<Arc<str>> = std::sync::OnceLock::new();
        static WT_TRACE_NAME: std::sync::OnceLock<Arc<str>> = std::sync::OnceLock::new();

        self.drain_event_tasks(idx, TaskRunLocation::Before, &compiled.name, tick_group, dt);

        if compiled.is_first_user_event {
            if compiled.runs_wt_bindings {
                self.variables.apply_staged_bindings();
                let name =
                    WT_TRACE_NAME.get_or_init(|| Arc::from(ModuleEventKind::EXECUTE_BINDINGS_WT));
                self.frame_trace.push(Arc::clone(name));
                let mut ctx =
                    self.make_context(ModuleEventKind::EXECUTE_BINDINGS_WT, tick_group, dt);
                handler(&mut ctx)?;
            }
            if compiled.runs_initialize && self.init_state == ModuleInitState::FirstUpdate {
                let name = INIT_TRACE_NAME.get_or_init(|| Arc::from(ModuleEventKind::INITIALIZE));
                self.frame_trace.push(Arc::clone(name));
                let mut ctx = self.make_context(ModuleEventKind::INITIALIZE, tick_group, dt);
                handler(&mut ctx)?;
            }
        }

        self.frame_trace.push(Arc::clone(&compiled.name));
        {
            let mut ctx = self.make_context(&compiled.name, tick_group, dt);
            handler(&mut ctx)?;
        }

        self.drain_event_tasks(idx, TaskRunLocation::After, &compiled.name, tick_group, dt);

        if matches!(compiled.kind, ModuleEventKind::ExecuteBindingsGt) {
            self.variables.capture_inputs();
        }
        self.tick_functions[idx].run_count += 1;

        if compiled.is_last_user_event {
            self.end_tick();
        }
        Ok(())
    }

    fn drain_event_tasks(
        &mut self,
        idx: usize,
        location: TaskRunLocation,
        event_name: &str,
        tick_group: TickGroup,
        dt: f32,
    ) {
        let queue = match location {
            TaskRunLocation::Before => &mut self.tick_functions[idx].pre_execute_tasks,
            TaskRunLocation::After => &mut self.tick_functions[idx].post_execute_tasks,
        };
        if queue.is_empty() {
            return;
        }
        let mut tasks = std::mem::take(queue);
        for task in tasks.drain(..) {
            let mut ctx = self.make_context(event_name, tick_group, dt);
            task(&mut ctx);
        }
        let queue = match location {
            TaskRunLocation::Before => &mut self.tick_functions[idx].pre_execute_tasks,
            TaskRunLocation::After => &mut self.tick_functions[idx].post_execute_tasks,
        };
        if queue.is_empty() {
            *queue = tasks;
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
                self.set_enabled(false);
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
