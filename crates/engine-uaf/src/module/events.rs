//! UE6 UAF module event, phase, tick group, dependency, and trait-event types.
//! Mirrors `UAF/Public/Script/ScriptEventPhase.h`, `UAF/Public/Module/TaskRunLocation.h`,
//! `UAF/Public/Module/SystemDependency.h`, `UAF/Public/Module/RigVMTrait_ModuleEventDependency.h`,
//! `UAF/Public/Module/ModuleEvents.h`, and `UAF/Public/TraitCore/TraitEvent*.h`.

use engine_core::EntityId;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::{any::Any, fmt, sync::Arc};

/// General ordering phase for module event linearization (`UE::UAF::EScriptEventPhase`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ScriptEventPhase {
    /// Runs before general execution (e.g., game-thread variable/binding snapshots).
    PreExecute = 0,
    /// General module event execution (e.g., `PrePhysics`, `PostPhysics`, custom events).
    #[default]
    Execute = 1,
}

/// Engine tick group associated with a module event (`ETickingGroup`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TickGroup {
    #[default]
    PrePhysics = 0,
    StartPhysics = 1,
    DuringPhysics = 2,
    EndPhysics = 3,
    PostPhysics = 4,
}

/// Position of a one-shot queued task relative to a module event (`UE::UAF::ETaskRunLocation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRunLocation {
    Before,
    After,
}

/// Cross-module dependency direction (`UE::UAF::ESystemDependency`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemDependency {
    /// Dependency executes before the specified event.
    Prerequisite,
    /// Dependency executes after the specified event.
    Subsequent,
}

/// Relative ordering between an external dependency and a module event
/// (`EAnimNextModuleEventDependencyOrdering`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventDependencyOrdering {
    /// The external target executes before this module event.
    Before,
    /// The external target executes after this module event.
    After,
}

/// Initialization policy for a module instance (`EAnimNextModuleInitMethod`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleInitMethod {
    None,
    InitializeAndPause,
    #[default]
    InitializeAndRun,
}

/// Lifecycle state machine of a module instance (`FAnimNextModuleInstance::EInitState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModuleInitState {
    #[default]
    NotInitialized,
    CreatingTasks,
    BindingTasks,
    FirstUpdate,
    Initialized,
}

/// Built-in and user-authored module event identities (`FRigUnit_AnimNextModuleEventBase`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ModuleEventKind {
    /// Compiler-injected game-thread binding collection (`ExecuteBindings_GT`).
    ExecuteBindingsGt,
    /// Compiler-injected worker-thread binding execution (`ExecuteBindings_WT`).
    ExecuteBindingsWt,
    /// One-shot initialization event executed on the first user event (`Initialize`).
    Initialize,
    /// User-authored scheduled event (such as `PrePhysics`, `PostPhysics`, or custom).
    UserEvent {
        name: Arc<str>,
        tick_group: TickGroup,
        end_tick_group: TickGroup,
        sort_order: i32,
        is_game_thread_task: bool,
    },
}

impl ModuleEventKind {
    pub const EXECUTE_BINDINGS_GT: &'static str = "ExecuteBindings_GT";
    pub const EXECUTE_BINDINGS_WT: &'static str = "ExecuteBindings_WT";
    pub const INITIALIZE: &'static str = "Initialize";
    pub const PRE_PHYSICS: &'static str = "PrePhysics";
    pub const POST_PHYSICS: &'static str = "PostPhysics";
    pub const END_PHYSICS: &'static str = "EndPhysics";

    pub fn name(&self) -> &str {
        match self {
            Self::ExecuteBindingsGt => Self::EXECUTE_BINDINGS_GT,
            Self::ExecuteBindingsWt => Self::EXECUTE_BINDINGS_WT,
            Self::Initialize => Self::INITIALIZE,
            Self::UserEvent { name, .. } => name,
        }
    }

    pub fn phase(&self) -> ScriptEventPhase {
        match self {
            Self::ExecuteBindingsGt | Self::ExecuteBindingsWt => ScriptEventPhase::PreExecute,
            Self::Initialize | Self::UserEvent { .. } => ScriptEventPhase::Execute,
        }
    }

    pub fn tick_group(&self) -> TickGroup {
        match self {
            Self::ExecuteBindingsGt | Self::ExecuteBindingsWt | Self::Initialize => {
                TickGroup::PrePhysics
            }
            Self::UserEvent { tick_group, .. } => *tick_group,
        }
    }

    pub fn end_tick_group(&self) -> TickGroup {
        match self {
            Self::ExecuteBindingsGt | Self::ExecuteBindingsWt | Self::Initialize => {
                TickGroup::PrePhysics
            }
            Self::UserEvent { end_tick_group, .. } => *end_tick_group,
        }
    }

    pub fn sort_order(&self) -> i32 {
        match self {
            Self::ExecuteBindingsGt => 0,
            Self::ExecuteBindingsWt => 1,
            Self::Initialize => i32::MIN,
            Self::UserEvent { sort_order, .. } => *sort_order,
        }
    }

    pub fn is_user_event(&self) -> bool {
        matches!(self, Self::UserEvent { .. })
    }

    /// Mirrors UE6: `ExecuteBindings_WT` and `Initialize` are non-task synthetic events
    /// invoked inside the first user event tick function.
    pub fn is_task(&self) -> bool {
        !matches!(self, Self::ExecuteBindingsWt | Self::Initialize)
    }

    pub fn is_game_thread_task(&self) -> bool {
        match self {
            Self::ExecuteBindingsGt => true,
            Self::ExecuteBindingsWt | Self::Initialize => false,
            Self::UserEvent {
                is_game_thread_task,
                ..
            } => *is_game_thread_task,
        }
    }
}

/// Target of a module event dependency (`FRigVMTrait_ModuleEventDependency` / `SystemDependency`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DependencyTarget {
    /// Named engine or scene system in `WorldSystemGraph` (e.g. `"NpcMover"`, `"PhysicsSimulation"`).
    WorldSystem { name: Arc<str> },
    /// Another event inside the same module (`entity = None`) or another actor's module.
    ModuleEvent {
        #[serde(default)]
        entity: Option<EntityId>,
        event: Arc<str>,
    },
}

/// Declared ordering edge attached to a module event (`FRigVMTrait_ModuleEventDependency`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleEventDependency {
    pub event_name: Arc<str>,
    pub ordering: EventDependencyOrdering,
    pub target: DependencyTarget,
}

impl ModuleEventDependency {
    pub fn world_system(
        event_name: impl Into<Arc<str>>,
        ordering: EventDependencyOrdering,
        system_name: impl Into<Arc<str>>,
    ) -> Self {
        Self {
            event_name: event_name.into(),
            ordering,
            target: DependencyTarget::WorldSystem {
                name: system_name.into(),
            },
        }
    }

    pub fn module_event(
        event_name: impl Into<Arc<str>>,
        ordering: EventDependencyOrdering,
        entity: Option<EntityId>,
        other_event: impl Into<Arc<str>>,
    ) -> Self {
        Self {
            event_name: event_name.into(),
            ordering,
            target: DependencyTarget::ModuleEvent {
                entity,
                event: other_event.into(),
            },
        }
    }
}

/// Event lifetime tracked across module ticks (`FTraitEventLifetime`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraitEventLifetime {
    /// Consumed after one tick (remaining = 1).
    #[default]
    Transient,
    /// Survives until explicitly invalidated.
    Infinite,
    /// Survives for the given number of module ticks.
    Ticks(u32),
}

impl TraitEventLifetime {
    pub fn decrement(&mut self) -> bool {
        match self {
            Self::Transient => {
                *self = Self::Ticks(0);
                true
            }
            Self::Infinite => false,
            Self::Ticks(n) => {
                *n = n.saturating_sub(1);
                *n == 0
            }
        }
    }

    pub fn is_expired(self) -> bool {
        matches!(self, Self::Ticks(0))
    }
}

/// Typed payload carried by a module `TraitEvent`.
#[derive(Clone, Default)]
pub enum TraitEventPayload {
    #[default]
    Empty,
    Bool(bool),
    Float(f32),
    Int(i64),
    Vec3(Vec3),
    Text(Arc<str>),
    Custom(Arc<dyn Any + Send + Sync>),
}

impl fmt::Debug for TraitEventPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "Empty"),
            Self::Bool(v) => f.debug_tuple("Bool").field(v).finish(),
            Self::Float(v) => f.debug_tuple("Float").field(v).finish(),
            Self::Int(v) => f.debug_tuple("Int").field(v).finish(),
            Self::Vec3(v) => f.debug_tuple("Vec3").field(v).finish(),
            Self::Text(v) => f.debug_tuple("Text").field(v).finish(),
            Self::Custom(_) => write!(f, "Custom(..)"),
        }
    }
}

/// Input or output event routed through a UAF module (`FAnimNextTraitEvent`).
#[derive(Clone, Debug)]
pub struct TraitEvent {
    pub name: Arc<str>,
    pub lifetime: TraitEventLifetime,
    pub valid: bool,
    pub payload: TraitEventPayload,
}

impl TraitEvent {
    pub fn new(name: impl Into<Arc<str>>) -> Self {
        Self {
            name: name.into(),
            lifetime: TraitEventLifetime::Transient,
            valid: true,
            payload: TraitEventPayload::Empty,
        }
    }

    pub fn with_lifetime(mut self, lifetime: TraitEventLifetime) -> Self {
        self.lifetime = lifetime;
        self
    }

    pub fn with_payload(mut self, payload: TraitEventPayload) -> Self {
        self.payload = payload;
        self
    }

    pub fn custom<T: Any + Send + Sync + 'static>(name: impl Into<Arc<str>>, value: T) -> Self {
        Self::new(name).with_payload(TraitEventPayload::Custom(Arc::new(value)))
    }

    pub fn downcast_payload<T: Any + Send + Sync + 'static>(&self) -> Option<&T> {
        match &self.payload {
            TraitEventPayload::Custom(arc) => arc.downcast_ref::<T>(),
            _ => None,
        }
    }

    pub fn mark_consumed(&mut self) {
        self.valid = false;
    }
}

/// Deferred action processed at `EndTick` (`FAnimNextModule_ActionEvent`).
/// Thread-safe actions execute immediately in `EndTick`; non-thread-safe actions
/// are moved to the main-thread action queue for deterministic game-thread execution.
pub struct ModuleActionEvent {
    pub name: Arc<str>,
    pub thread_safe: bool,
    action: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl ModuleActionEvent {
    pub fn game_thread(
        name: impl Into<Arc<str>>,
        action: impl FnOnce() + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            thread_safe: false,
            action: Some(Box::new(action)),
        }
    }

    pub fn any_thread(
        name: impl Into<Arc<str>>,
        action: impl FnOnce() + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            thread_safe: true,
            action: Some(Box::new(action)),
        }
    }

    pub fn execute(&mut self) -> bool {
        if let Some(f) = self.action.take() {
            f();
            true
        } else {
            false
        }
    }
}

impl fmt::Debug for ModuleActionEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModuleActionEvent")
            .field("name", &self.name)
            .field("thread_safe", &self.thread_safe)
            .field("pending", &self.action.is_some())
            .finish()
    }
}
