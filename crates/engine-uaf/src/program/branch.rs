//! A single set of resolved child contributions drives relevance, sync and the VM.
use super::{TraitUpdate, machine, registry};

pub(super) struct Branch {
    pub inputs: Vec<usize>,
    pub driver: Driver,
}

pub(super) enum Driver {
    Traits,
    Slot(super::slot::Slot),
    Chooser(super::slot::Chooser),
    Machine(machine::Machine),
}

#[derive(Default, Clone, Debug)]
pub(super) struct Route {
    pub selected: usize,
    pub elapsed: f32,
    pub weights: Vec<f32>,
    pub blend: Transition,
    pub path: machine::ActivePath,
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
    pub fn select(&mut self, target: usize, duration: f32, curve: super::BlendCurve) {
        if duration > 0. {
            // Capture all current contributions, including an interrupted fade.
            self.blend.source.clone_from(&self.weights);
            self.blend.target = target;
            self.blend.elapsed = 0.;
            self.blend.duration = duration;
            self.blend.curve = curve;
        } else {
            self.blend.duration = 0.;
            self.weights.fill(0.);
            self.weights[target] = 1.;
        }
    }

    pub fn advance(&mut self, dt: f32) {
        let b = &mut self.blend;
        if b.duration <= 0. {
            return;
        }
        b.elapsed += dt;
        if b.elapsed >= b.duration {
            let target = b.target;
            self.select(target, 0., Default::default());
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
    target: usize,
    elapsed: f32,
    duration: f32,
    curve: super::BlendCurve,
}
