//! Owned action graphs. Requests enter the next Update, never a partially
//! evaluated VM. Each activation owns its clocks, state machines and traits.
use super::*;
use anyhow::{Context, Result, ensure};
use engine_core::EntityId;

/// Default maximum concurrent live sub-layers per `BlendStack` node (mirrors UE6 `BlendStack`
/// bounded layer budget). Pushing beyond this limit automatically collapses the oldest layer
/// into an exponential `DeadBlend` residual so live FK & memory stay strictly `O(1)`.
pub const MAX_BLEND_STACK_LAYERS: usize = 4;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    pub graph: serde_json::Value,
    pub mask: Option<String>,
    #[serde(default)]
    pub additive: bool,
    #[serde(default)]
    pub rotation_space: crate::BlendRotationSpace,
    #[serde(default)]
    blend_in_s: f32,
    #[serde(default)]
    blend_out_s: f32,
    #[serde(default)]
    blend: blend::Spec,
    until: Option<String>,
}

pub(super) struct Action {
    pub name: Arc<str>,
    pub graph: EvaluationGraph,
    pub mask: Mask,
    pub additive: bool,
    pub rotation_space: crate::BlendRotationSpace,
    fade_in: f32,
    fade_out: f32,
    pub profile: blend::Profile,
    until: Option<usize>,
}
impl Action {
    pub fn compile(
        name: String,
        spec: Spec,
        mask: Mask,
        graph: EvaluationGraph,
        bones: &[String],
        abstract_skeleton: Option<&crate::DefaultAbstractSkeleton>,
        schema: Option<&crate::AttributeSchema>,
    ) -> Result<Self> {
        ensure!(
            !name.trim().is_empty()
                && [spec.blend_in_s, spec.blend_out_s]
                    .iter()
                    .all(|d| d.is_finite() && *d >= 0.),
            "invalid duration or action name '{name}'"
        );
        let until = spec.until.map(|n| graph.layout.sequence(&n)).transpose()?;
        if let Some(clock) = until {
            ensure!(
                !graph.sequences[clock].looping,
                "action {name} cannot finish on a looping player"
            );
        }
        let profile = spec
            .blend
            .compile(bones, abstract_skeleton, schema)
            .with_context(|| format!("action '{name}'"))?;
        Ok(Self {
            profile,
            name: name.into(),
            graph,
            mask,
            additive: spec.additive,
            rotation_space: spec.rotation_space,
            fade_in: spec.blend_in_s,
            fade_out: spec.blend_out_s,
            until,
        })
    }
}
pub(super) struct Stack {
    pub node: usize,
    pub max_active_layers: usize,
    pub actions: Vec<Action>,
}

/// Scoped to the actor, graph revision and owning stack. Stable through
/// compaction and checkpoint restore, even with repeated copies of one action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerId {
    actor: EntityId,
    graph: u64,
    pub(super) stack: usize,
    serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerPhase {
    Queued,
    Entering,
    Playing,
    Leaving,
}

pub struct LayerView<'a> {
    pub id: LayerId,
    pub name: &'a str,
    pub phase: LayerPhase,
    pub suspended: bool,
    pub weight: f32,
    pub method: BlendMethod,
    pub captured: bool,
    pub graph: &'a EvaluationGraph,
    pub instance: &'a UafInstance,
}

#[derive(Clone, Debug)]
pub(super) struct Playing {
    pub id: LayerId,
    pub action: usize,
    pub instance: Box<UafInstance>,
    pub phase: LayerPhase,
    pub suspended: bool,
    pub weight: f32,
    pub replacement: Option<f32>,
    pub capture: Option<Box<transition::Capture>>,
    retire: bool,
    stop: bool,
    elapsed: f32,
    pub ramp: blend::Ramp,
}

#[derive(Clone, Debug)]
pub(super) struct StackDeadBlend {
    pub capture: Box<transition::Capture>,
    pub elapsed: f32,
    pub duration: f32,
}

#[derive(Default, Clone, Debug)]
pub(super) struct State {
    serial: u64,
    pub entries: Vec<Playing>,
    /// Newest-first transition state and live layer count for each compiled stack.
    transitions: Vec<(Transition, usize)>,
    overflow_graph: u64,
    /// Per-stack `DeadBlend` residual seeded when overflowing `max_active_layers`.
    pub overflow_blends: Vec<Option<StackDeadBlend>>,
}

#[derive(Default, Clone, Copy, Debug)]
enum Transition {
    #[default]
    Open,
    Freeze,
    Retire,
}

impl EvaluationGraph {
    pub(crate) fn instance_history_scope(
        &self,
        actor: &UafInstance,
        indexed: bool,
    ) -> crate::HistoryScope {
        let mut scope = self.history_scope(indexed);
        if actor.program.layers.is_some() {
            for entry in self.layers(actor) {
                scope = scope.max(entry.graph.instance_history_scope(entry.instance, indexed));
            }
        }
        scope
    }

    /// Push an independently ticking instance. Starting two copies of the
    /// same action is supported. The base graph retains movement authority.
    pub fn push_layer(
        &self,
        actor: &mut UafInstance,
        stack: &str,
        action: &str,
    ) -> Result<LayerId> {
        self.enqueue(actor, stack, action, None)
    }

    /// Crossfade from the whole live stack into a new action over its base.
    /// The newest target may itself be replaced, even during its first fade.
    pub fn transition_to(
        &self,
        actor: &mut UafInstance,
        stack: &str,
        action: &str,
        duration_s: f32,
    ) -> Result<LayerId> {
        ensure!(
            duration_s.is_finite() && duration_s >= 0.,
            "invalid transition duration"
        );
        self.enqueue(actor, stack, action, Some(duration_s))
    }

    fn enqueue(
        &self,
        actor: &mut UafInstance,
        stack: &str,
        action: &str,
        replacement: Option<f32>,
    ) -> Result<LayerId> {
        let (slot, def) = self
            .stacks
            .iter()
            .enumerate()
            .find(|(_, s)| self.nodes[s.node].name.as_ref() == stack)
            .with_context(|| format!("unknown dynamic stack '{stack}'"))?;
        let index = def
            .actions
            .iter()
            .position(|a| a.name.as_ref() == action)
            .with_context(|| format!("unknown action '{action}' on '{stack}'"))?;
        let mut child = Box::new(UafInstance::new_layer(
            actor.entity,
            actor.phase_offset,
            actor.upper_body_overlay,
        ));
        child
            .desired_clip_range
            .clone_from(&actor.desired_clip_range);
        child.databases.clone_from(&actor.databases);
        child.mirrored = actor.mirrored;
        child.playback_speed = actor.playback_speed;
        let state = actor.program.layers.get_or_insert_with(Default::default);
        state.serial = state
            .serial
            .checked_add(1)
            .context("layer serial exhausted")?;
        let id = LayerId {
            actor: actor.entity,
            graph: self.id,
            stack: slot,
            serial: state.serial,
        };
        state.entries.push(Playing {
            id,
            action: index,
            instance: child,
            phase: LayerPhase::Queued,
            weight: 0.,
            suspended: false,
            replacement,
            capture: transition::Capture::new(def.actions[index].profile.method, replacement),
            retire: false,
            stop: false,
            elapsed: 0.,
            ramp: Default::default(),
        });
        Ok(id)
    }

    pub fn layers<'a>(&'a self, actor: &'a UafInstance) -> impl Iterator<Item = LayerView<'a>> {
        actor
            .program
            .layers
            .iter()
            .flat_map(|s| &s.entries)
            .filter(|p| p.id.graph == self.id)
            .map(|p| {
                let a = &self.stacks[p.id.stack].actions[p.action];
                LayerView {
                    id: p.id,
                    name: &a.name,
                    phase: p.phase,
                    suspended: p.suspended,
                    weight: p.weight,
                    method: a.profile.method,
                    captured: p.captured(),
                    graph: &a.graph,
                    instance: &p.instance,
                }
            })
    }

    /// Route parameter and event writes through the child graph's own handles.
    pub fn layer_mut<'a>(
        &'a self,
        actor: &'a mut UafInstance,
        id: LayerId,
    ) -> Option<(&'a EvaluationGraph, &'a mut UafInstance)> {
        if self.id != id.graph || actor.entity != id.actor {
            return None;
        }
        let p = actor
            .program
            .layers
            .as_mut()?
            .entries
            .iter_mut()
            .find(|p| p.id == id)?;
        Some((
            &self.stacks[id.stack].actions[p.action].graph,
            &mut p.instance,
        ))
    }

    pub fn stop_layer(&self, actor: &mut UafInstance, id: LayerId) -> bool {
        if id.graph != self.id || id.actor != actor.entity {
            return false;
        }
        if let Some(p) = actor
            .program
            .layers
            .as_mut()
            .and_then(|s| s.entries.iter_mut().find(|p| p.id == id))
        {
            p.stop = true;
            true
        } else {
            false
        }
    }
}

impl Playing {
    pub fn captured(&self) -> bool {
        self.capture.as_ref().is_some_and(|capture| capture.ready())
    }

    pub fn needs_pose(&self) -> bool {
        // A transition may allocate a capture while the previous graph's
        // evaluation is still pending. Only Update can admit the new action.
        self.phase != LayerPhase::Queued && (self.ramp.enter > 0. || self.capture.is_some())
    }

    fn release(&mut self, parent: &mut timeline::Clocks) {
        let p = &mut self.instance.program;
        p.clocks.events.clear();
        p.clocks.reset();
        if let Some(layers) = p.layers.as_mut() {
            for entry in &mut layers.entries {
                entry.release(&mut p.clocks);
            }
        }
        p.memory.exit(&self.instance.last_update.active);
        parent.forward(&p.clocks, self.id);
    }

    fn advance(&mut self, spec: &Action, dt: f32) -> bool {
        if self.stop && self.phase != LayerPhase::Leaving {
            if self.phase == LayerPhase::Queued || spec.fade_out <= 0. || self.ramp.enter <= 0. {
                return false;
            }
            if !self.captured() {
                self.capture = None;
            }
            self.elapsed = 0.;
            self.phase = LayerPhase::Leaving;
        }
        if self.phase == LayerPhase::Queued {
            self.phase = LayerPhase::Entering;
        } else {
            self.elapsed += dt.max(0.);
        }
        match self.phase {
            LayerPhase::Entering => {
                let duration = self.replacement.unwrap_or(spec.fade_in);
                self.ramp.enter = if duration <= 0. {
                    spec.profile.longest
                } else {
                    (self.elapsed / duration).min(spec.profile.longest)
                };
                if self.ramp.enter >= spec.profile.longest {
                    self.phase = LayerPhase::Playing;
                }
            }
            LayerPhase::Leaving => {
                self.ramp.leave = self.elapsed / spec.fade_out;
                if self.ramp.leave >= spec.profile.longest {
                    return false;
                }
            }
            _ => {}
        }
        self.weight = spec.profile.alpha(self.ramp, 1.);
        true
    }
}

impl State {
    pub fn update(
        &mut self,
        graph: &EvaluationGraph,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        active: &NodeSet,
        parent: &mut timeline::Clocks,
        history: &mut crate::PoseHistory,
    ) -> bool {
        let mut refresh = self.resolve_transitions_and_limits(graph, active, ctx.dt);
        self.entries.retain_mut(|p| {
            if p.retire {
                p.release(parent);
                refresh = true;
                return false;
            }
            let id = p.id;
            let spec = &graph.stacks[id.stack].actions[p.action];
            let child = &mut p.instance;
            // The root collects display history. Borrow it for established
            // readers without copying complete skeleton frames into each layer.
            let bound = child.program.graph_id == spec.graph.id;
            if bound {
                std::mem::swap(history, &mut child.history);
            }
            let dropped = child.program.clocks.dropped;
            refresh |= spec.graph.update(stack, ctx, child);
            if bound {
                std::mem::swap(history, &mut child.history);
            }
            parent.dropped = parent
                .dropped
                .saturating_add(child.program.clocks.dropped.saturating_sub(dropped));
            parent.forward(&child.program.clocks, id);
            p.stop |= spec
                .until
                .and_then(|clock| child.sequence_state(clock))
                .is_some_and(|s| s.finished);
            true
        });
        refresh
    }

    fn resolve_transitions_and_limits(
        &mut self,
        graph: &EvaluationGraph,
        active: &NodeSet,
        dt_raw: f32,
    ) -> bool {
        let mut refresh = false;
        // Visit newest first. A transition owns all older contributions in
        // the same stack, but never later overlays or a different stack.
        self.transitions.clear();
        self.transitions
            .resize(graph.stacks.len(), (Transition::Open, 0));
        if self.overflow_graph != graph.id {
            // Captures belong to the old pose layout, even if stack names and
            // indices are reused. Entries must still retire via Playing::release
            // to close notify windows and preserve requests queued for this graph.
            self.overflow_graph = graph.id;
            self.overflow_blends.clear();
            self.overflow_blends
                .resize_with(graph.stacks.len(), || None);
        }
        let dt = dt_raw.max(0.0);
        for (slot, ob) in self.overflow_blends.iter_mut().enumerate() {
            if let Some(blend) = ob.as_mut() {
                blend.elapsed += dt;
                refresh = true;
                if !active.contains(graph.stacks[slot].node)
                    || blend.duration <= 1e-4
                    || blend.elapsed >= blend.duration
                {
                    *ob = None;
                }
            }
        }
        for p in self.entries.iter_mut().rev() {
            let slot = p.id.stack;
            if p.id.graph != graph.id || !active.contains(graph.stacks[slot].node) {
                p.retire = true;
                continue;
            }
            let (transition, live_count) = &mut self.transitions[slot];
            match transition {
                Transition::Retire => p.retire = true,
                Transition::Freeze => {
                    // An action that never became relevant must not fire notifies.
                    p.retire = p.phase == LayerPhase::Queued;
                    p.suspended = true;
                }
                Transition::Open => {
                    p.suspended = false;
                    let spec = &graph.stacks[slot].actions[p.action];
                    let previous = p.phase;
                    p.retire = !p.advance(spec, dt_raw);
                    refresh |= previous != LayerPhase::Playing || p.phase != LayerPhase::Playing;
                    if !p.retire && p.replacement.is_some() {
                        *transition = if p.phase == LayerPhase::Playing {
                            p.replacement = None;
                            p.capture = None;
                            Transition::Retire
                        } else if p.captured() {
                            Transition::Retire
                        } else {
                            Transition::Freeze
                        };
                    }
                }
            }
            // Frozen sources still own clocks, pose buffers and evaluation work.
            // Charge them against the same budget as live overlays, newest first.
            if p.retire {
                continue;
            }
            if *live_count < graph.stacks[slot].max_active_layers {
                *live_count += 1;
                continue;
            }
            p.retire = true;
            let duration = 0.25;
            if let Some(capture) = transition::Capture::from_two_poses(
                &p.instance.prev_pose,
                &p.instance.current_pose,
                p.instance.prev_dt,
                duration,
            ) {
                self.overflow_blends[slot] = Some(StackDeadBlend {
                    capture,
                    elapsed: 0.0,
                    duration,
                });
            }
        }
        refresh
    }
}
