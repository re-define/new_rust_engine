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

mod events;
mod scheduler;
#[cfg(test)]
mod tests;
mod variables;

pub use events::{
    DependencyTarget, EventDependencyOrdering, ModuleActionEvent, ModuleEventDependency,
    ModuleEventKind, ModuleInitMethod, ModuleInitState, ScriptEventPhase, SystemDependency,
    TaskRunLocation, TickGroup, TraitEvent, TraitEventLifetime, TraitEventPayload,
};
pub use scheduler::{
    CompiledModuleEvent, CrossModuleDependency, ModuleEventTickFunction, ModuleTask,
    ModuleTaskContext, ScheduledModuleEvent, UafModule, UafModuleInstance, UafModuleSpec,
    UserEventSpec, schedule_module_waves,
};
pub use variables::{
    ModuleVariableContainer, ModuleVariableLayout, VariableHandle, VariableScope, VariableSpec,
    VariableValue,
};
