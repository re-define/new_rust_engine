//! UE6 UAF Module Events, Dependencies, Scoped Variables, and Lifecycle Scheduling.
//!
//! Models UE6's `UUAFSystem` / `FAnimNextModuleInstance` / `FModuleEventTickFunction`
//! execution model:
//! - Synthetic pre-execution events (`ExecuteBindings_GT`, `ExecuteBindings_WT`) and
//!   one-shot `Initialize` hooked onto the first user event;
//! - User-authored events assigned to `TickGroup`s (`PrePhysics`, `PostPhysics`, `EndPhysics`,
//!   etc.) with explicit `Before` / `After` dependencies against World systems or other modules;
//! - Per-event `Before` / `After` one-shot task queues (`TaskRunLocation`), input/output
//!   `TraitEvent` lifetime tracking, double-buffered `OutputVariableContext`, and `EndTick`
//!   dispatch of thread-safe vs main-thread `ModuleActionEvent`s.

mod definition;
mod events;
mod instance;
#[cfg(test)]
mod tests;
mod variables;
mod waves;

pub use definition::{CompiledModuleEvent, UafModule, UafModuleSpec, UserEventSpec};
pub use events::{
    DependencyTarget, EventDependencyOrdering, ModuleActionEvent, ModuleEventDependency,
    ModuleEventKind, ModuleInitMethod, ModuleInitState, ScriptEventPhase, SystemDependency,
    TaskRunLocation, TickGroup, TraitEvent, TraitEventLifetime, TraitEventPayload,
};
pub use instance::{
    CrossModuleDependency, ModuleEventTickFunction, ModuleTask, ModuleTaskContext,
    UafModuleInstance,
};
pub use variables::{
    ModuleVariableContainer, ModuleVariableLayout, VariableHandle, VariableScope, VariableSpec,
    VariableValue,
};
pub use waves::{ScheduledModuleEvent, schedule_module_waves};
