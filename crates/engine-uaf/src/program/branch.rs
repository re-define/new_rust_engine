//! A single set of resolved child contributions drives relevance, sync and the VM.
use super::{BlendCurve, BlendMethod, TraitUpdate, blend, machine, registry, transition};

pub(super) struct Branch {
    pub inputs: Vec<usize>,
    pub driver: Driver,
}

pub(super) enum Driver {
    Traits,
    Slot(super::slot::Slot),
    Chooser(super::slot::Chooser),
    Proxy(super::slot::ProxyPlayer),
    Machine(machine::Machine),
}

#[derive(Default, Clone, Debug)]
pub(super) struct Route {
    pub selected: usize,
    pub elapsed: f32,
    pub weights: Vec<f32>,
    pub blend: Transition,
    pub path: machine::ActivePath,
    /// Optional on-demand capture state for `Freeze` / `Inertial` / `DeadBlend` branch transitions.
    pub capture: Option<Box<transition::Capture>>,
    pub capture_profile: Option<blend::Profile>,
    /// Tracks whether `OnCreate` / `OnLoop` Chooser or ProxyPlayer has locked its current selection.
    pub locked: bool,
    /// Last observed loop count on the active sequence (for `EvaluationFrequency::OnLoop`).
    pub last_loop_count: u64,
}

impl Branch {
    pub fn instantiate(&self) -> Route {
        Route {
            weights: vec![0.; self.inputs.len()],
            ..Default::default()
        }
    }

    pub fn active<'a>(&'a self, route: &'a Route) -> impl Iterator<Item = (usize, f32)> + 'a {
        self.inputs
            .iter()
            .copied()
            .zip(route.weights.iter().copied())
            .filter(|(_, w)| *w > 0.)
    }
}

impl Route {
    pub fn select_transition(
        &mut self,
        target: usize,
        duration: f32,
        curve: BlendCurve,
        method: BlendMethod,
        rotation_space: crate::BlendRotationSpace,
    ) {
        if duration > 0. {
            let has_other_source = self
                .weights
                .iter()
                .enumerate()
                .any(|(i, &w)| i != target && w > 0.);
            // Capture all current contributions, including an interrupted fade.
            self.blend.source.clone_from(&self.weights);
            self.blend.target = target;
            self.blend.elapsed = 0.;
            self.blend.duration = duration;
            self.blend.curve = curve;
            self.blend.method = method;
            self.blend.rotation_space = rotation_space;
            if method != BlendMethod::Live && has_other_source {
                self.capture = transition::Capture::new(method, Some(duration));
                self.capture_profile = Some(blend::Profile::uniform_with_curve(method, curve));
            } else {
                self.capture = None;
                self.capture_profile = None;
            }
        } else {
            self.blend.duration = 0.;
            self.blend.method = BlendMethod::Live;
            self.blend.rotation_space = rotation_space;
            self.capture = None;
            self.capture_profile = None;
            self.weights.fill(0.);
            if let Some(slot) = self.weights.get_mut(target) {
                *slot = 1.;
            }
        }
    }

    #[inline]
    pub fn capture_normalized_time(&self) -> f32 {
        if self.blend.duration <= 0. {
            1.
        } else {
            (self.blend.elapsed / self.blend.duration).clamp(0., 1.)
        }
    }

    #[inline]
    pub fn is_capturing_source(&self) -> bool {
        self.blend.duration > 0. && self.capture.as_ref().is_some_and(|c| !c.ready())
    }

    #[inline]
    pub fn has_ready_capture(&self) -> bool {
        self.blend.duration > 0. && self.capture.as_ref().is_some_and(|c| c.ready())
    }

    pub fn advance(&mut self, dt: f32) {
        let b = &mut self.blend;
        if b.duration <= 0. {
            return;
        }
        b.elapsed += dt;
        if b.elapsed >= b.duration {
            let target = b.target;
            let space = b.rotation_space;
            self.select_transition(target, 0., Default::default(), BlendMethod::Live, space);
            return;
        }
        if self.capture.as_ref().is_some_and(|c| c.ready()) {
            // Source pose is captured; prune outgoing branch immediately.
            self.weights.fill(0.);
            self.weights[b.target] = 1.;
            return;
        }
        let t = b.elapsed / b.duration;
        let t = b.curve.sample(t);
        for (w, source) in self.weights.iter_mut().zip(&b.source) {
            *w = source * (1. - t);
        }
        self.weights[b.target] += t;
    }

    pub fn queue(
        &mut self,
        memory: &registry::TraitMemory,
        indices: std::ops::Range<usize>,
        info: &TraitUpdate,
    ) {
        let route = &mut self.weights;
        route.fill(0.);
        if let Some(first) = route.first_mut() {
            *first = 1.;
        }
        memory.queue(indices, info, route);
        // Ignore invalid weights. The sum of two f32::MAX inputs is a valid half blend.
        let mut total = 0.;
        for w in route.iter_mut() {
            if !w.is_finite() || *w < 0. {
                *w = 0.;
            }
            total += *w as f64;
        }
        if total > 0. {
            for w in route {
                *w = (*w as f64 / total) as f32;
            }
        }
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct Transition {
    source: Vec<f32>,
    pub target: usize,
    elapsed: f32,
    duration: f32,
    curve: BlendCurve,
    pub method: BlendMethod,
    pub rotation_space: crate::BlendRotationSpace,
}
