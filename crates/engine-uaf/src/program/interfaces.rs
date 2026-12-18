//! Type-erased dispatch is confined to extension bindings. A graph owns immutable
//! implementations, each relevant actor owns its own typed instance data.
use super::registry::{Binding, Handler, TraitUpdate};
use crate::{CompactPose, UafEvalContext};
use std::any::Any;

/// A typed result requested by a higher layer. Use a distinct result type for
/// each capability. The producer only runs for the requested type.
pub struct InterfaceQuery<'a>(&'a mut dyn Any);
impl InterfaceQuery<'_> {
    pub fn provide<T: 'static>(&mut self, produce: impl FnOnce() -> T) {
        if let Some(result) = self.0.downcast_mut::<Option<T>>() {
            *result = Some(produce());
        }
    }
}

/// A read-only view of the layers below the caller, ending at this node's base.
/// Re-querying through the provider's own view implements Super without cycles.
#[derive(Clone, Copy, Default)]
pub struct TraitView<'a> {
    pub(super) bindings: &'a [Binding],
    pub(super) states: &'a [Slot],
}
impl TraitView<'_> {
    pub fn query<T: 'static>(self) -> Option<T> {
        let mut result: Option<T> = None;
        for i in (0..self.bindings.len()).rev() {
            if let Handler::General(extension) = &self.bindings[i].implementation {
                let lower = Self {
                    bindings: &self.bindings[..i],
                    states: &self.states[..i],
                };
                extension.provide(&self.states[i], lower, &mut InterfaceQuery(&mut result));
                if result.is_some() {
                    break;
                }
            }
        }
        result
    }
}

/// Stateful base nodes and stackable decorators. All mutable callbacks run
/// during Update. Evaluation sees the selected children and frozen state.
pub trait AnimationTrait: Send + Sync + 'static {
    /// Extensions can opt out, or request only hip and ankle positions.
    /// Preserve the full history contract for undeclared readers.
    fn history_scope(&self) -> crate::HistoryScope {
        crate::HistoryScope::Full
    }
    type State: Default + Clone + Send + Sync + 'static;
    fn validate_inputs(&self, _count: usize) -> anyhow::Result<()> {
        Ok(())
    }
    fn provide(
        &self,
        _state: &Self::State,
        _lower: TraitView<'_>,
        _query: &mut InterfaceQuery<'_>,
    ) {
    }
    fn on_enter(&self, _input: &TraitUpdate<'_, '_>, _state: &mut Self::State) {}
    fn pre_update(&self, _input: &TraitUpdate<'_, '_>, _state: &mut Self::State) {}
    /// For trait_node, edit the contribution of each input in declaration order.
    /// The base receives [1, 0, ...]. Zero total selects the reference pose.
    fn queue_children(
        &self,
        _input: &TraitUpdate<'_, '_>,
        _state: &Self::State,
        _weights: &mut [f32],
    ) {
    }
    fn post_update(&self, _input: &TraitUpdate<'_, '_>, _state: &mut Self::State) {}
    fn on_exit(&self, _state: &mut Self::State) {}
    fn evaluate(
        &self,
        _ctx: &UafEvalContext<'_>,
        _state: &Self::State,
        _lower: TraitView<'_>,
        _pose: &mut CompactPose,
    ) {
    }
}

trait State: Any + Send + Sync {
    fn duplicate(&self) -> Box<dyn State>;
}
impl<T: Any + Clone + Send + Sync> State for T {
    fn duplicate(&self) -> Box<dyn State> {
        Box::new(self.clone())
    }
}

#[derive(Default)]
pub(super) struct Slot(Option<Box<dyn State>>);
impl Clone for Slot {
    fn clone(&self) -> Self {
        Self(self.0.as_deref().map(State::duplicate))
    }
}
impl Slot {
    fn get<T: 'static>(&self) -> &T {
        (self.0.as_deref().expect("active binding") as &dyn Any)
            .downcast_ref()
            .expect("bound state type")
    }
    fn get_mut<T: 'static>(&mut self) -> &mut T {
        (self.0.as_deref_mut().expect("active binding") as &mut dyn Any)
            .downcast_mut()
            .expect("bound state type")
    }
}

/// No runtime casts at call sites or unsafe storage. The binding that creates
/// the slot is the only one permitted to downcast it.
pub(super) trait Dispatch: Send + Sync {
    fn history_scope(&self) -> crate::HistoryScope;
    fn validate(&self, count: usize) -> anyhow::Result<()>;
    fn provide(&self, state: &Slot, lower: TraitView<'_>, query: &mut InterfaceQuery<'_>);
    fn enter(&self, input: &TraitUpdate<'_, '_>, state: &mut Slot);
    fn pre(&self, input: &TraitUpdate<'_, '_>, state: &mut Slot);
    fn queue(&self, input: &TraitUpdate<'_, '_>, state: &Slot, weights: &mut [f32]);
    fn post(&self, input: &TraitUpdate<'_, '_>, state: &mut Slot);
    fn exit(&self, state: &mut Slot);
    fn evaluate(
        &self,
        ctx: &UafEvalContext<'_>,
        state: &Slot,
        lower: TraitView<'_>,
        pose: &mut CompactPose,
    );
}
impl<T: AnimationTrait> Dispatch for T {
    fn history_scope(&self) -> crate::HistoryScope {
        AnimationTrait::history_scope(self)
    }
    fn validate(&self, count: usize) -> anyhow::Result<()> {
        self.validate_inputs(count)
    }
    fn provide(&self, state: &Slot, lower: TraitView<'_>, query: &mut InterfaceQuery<'_>) {
        AnimationTrait::provide(self, state.get(), lower, query);
    }
    fn enter(&self, input: &TraitUpdate<'_, '_>, state: &mut Slot) {
        state.0 = Some(Box::<T::State>::default());
        self.on_enter(input, state.get_mut());
    }
    fn pre(&self, input: &TraitUpdate<'_, '_>, state: &mut Slot) {
        self.pre_update(input, state.get_mut());
    }
    fn queue(&self, input: &TraitUpdate<'_, '_>, state: &Slot, weights: &mut [f32]) {
        self.queue_children(input, state.get(), weights);
    }
    fn post(&self, input: &TraitUpdate<'_, '_>, state: &mut Slot) {
        self.post_update(input, state.get_mut());
    }
    fn exit(&self, state: &mut Slot) {
        self.on_exit(state.get_mut());
        state.0 = None;
    }
    fn evaluate(
        &self,
        ctx: &UafEvalContext<'_>,
        state: &Slot,
        lower: TraitView<'_>,
        pose: &mut CompactPose,
    ) {
        AnimationTrait::evaluate(self, ctx, state.get(), lower, pose);
    }
}
