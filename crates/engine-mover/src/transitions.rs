//! Pluggable movement transitions decoupled from `MovementMode` implementations,
//! plus UE6-modeled `RemainingMs` intra-tick substep time refunding (`UMovementModeStateMachine`).

use crate::modes::ModeId;
use crate::modifiers::SimBlackboard;
use crate::mover::{MoverInputCmd, MoverSyncState};

/// Maximum intra-tick time refunds per fixed simulation step (`16.67 ms`) preventing
/// infinite mode-ping-pong loops while allowing immediate mode handoffs (e.g. Falling -> Walking).
pub const MAX_SUBSTEP_REFUNDS: u8 = 3;

/// Result of evaluating a pluggable [`MovementTransition`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransitionEvalResult {
    /// Target mode to enter if the transition fired (`None` = stay in current mode).
    pub next_mode: Option<ModeId>,
    /// When `true`, any unconsumed substep time (`remaining_dt`) is refunded to the newly
    /// entered mode within the exact same fixed simulation tick.
    pub refund_time: bool,
}

impl TransitionEvalResult {
    pub const NONE: Self = Self {
        next_mode: None,
        refund_time: false,
    };

    #[inline]
    pub const fn to(mode: ModeId, refund_time: bool) -> Self {
        Self {
            next_mode: Some(mode),
            refund_time,
        }
    }
}

/// Pluggable movement transition rule (global or scoped to a specific [`ModeId`]).
/// Mirrors UE6 `UBaseMovementModeTransition::OnEvaluate` / `OnTrigger`.
pub trait MovementTransition: Send + Sync + 'static {
    fn evaluate(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        blackboard: &SimBlackboard,
        dt: f32,
    ) -> TransitionEvalResult;

    fn on_trigger(&self, _state: &mut MoverSyncState, _blackboard: &mut SimBlackboard) {}
}
