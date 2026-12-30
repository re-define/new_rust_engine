//! Marker-relative phase synchronization and event delivery in Update.
//! One leader per group advances time and emits events, independent of pose cadence.
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    Instant,
    Begin,
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnimationNotify {
    /// Actor-local delivery order, assigned after sorting all sources.
    pub serial: u64,
    /// Fixed simulation tick, or None for a presentation-only graph.
    pub step_id: Option<u64>,
    /// Outer owned layer, for disambiguating repeated graph instances.
    pub layer: Option<super::LayerId>,
    pub node: Arc<str>,
    pub name: Arc<str>,
    pub kind: NotifyKind,
    /// Fraction of this Update interval, in playback order.
    pub fraction: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    name: String,
    phase: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Notify {
    name: Arc<str>,
    phase: f64,
    end: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Timeline {
    pub group: Option<String>,
    priority: i16,
    markers: Vec<Marker>,
    notifies: Vec<Notify>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoopMode {
    #[default]
    Auto,
    ForceLoop,
    ForceNonLoop,
}
impl LoopMode {
    pub(super) fn resolve(self, asset: bool) -> bool {
        match self {
            Self::Auto => asset,
            Self::ForceLoop => true,
            Self::ForceNonLoop => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SequenceState {
    pub active: bool,
    pub looping: bool,
    pub leader: bool,
    pub frame: f64,
    pub phase: f64,
    pub finished: bool,
    pub just_finished: bool,
    pub loops_this_update: u64,
}

pub(super) struct Sequence {
    pub looping: bool,
    pub node: usize,
    pub start: usize,
    pub len: usize,
    pub rate: f32,
    pub timeline: Timeline,
    pub tracks: Vec<super::values::Track>,
    // Sorted unwrapped knots in the common marker order. Last is the first + 1.
    pub knots: Vec<f64>,
}

impl Sequence {
    fn span(&self) -> f64 {
        if self.looping {
            self.len as f64
        } else {
            (self.len - 1) as f64
        }
    }
    fn validate(&self) -> Result<()> {
        let t = &self.timeline;
        let valid = |phase: f64| (0.0..1.0).contains(&phase);
        ensure!(
            self.rate.is_finite() && self.rate > 0. && self.rate <= 1024.,
            "invalid sequence rate"
        );
        ensure!(
            t.group.as_ref().is_none_or(|g| !g.trim().is_empty()),
            "empty sync group"
        );
        for (i, m) in t.markers.iter().enumerate() {
            ensure!(
                !m.name.trim().is_empty()
                    && valid(m.phase)
                    && t.markers[..i]
                        .iter()
                        .all(|p| p.name != m.name && p.phase < m.phase),
                "sync markers must be named, unique and strictly ordered in [0,1)"
            );
        }
        ensure!(t.notifies.len() <= 256, "too many sequence notifies");
        for n in &t.notifies {
            ensure!(
                !n.name.trim().is_empty()
                    && (valid(n.phase) || (!self.looping && n.phase == 1. && n.end.is_none()))
                    && n.end
                        .is_none_or(|e| (valid(e) || (!self.looping && e == 1.)) && e != n.phase),
                "invalid notify name or phase"
            );
        }
        Ok(())
    }
    fn map_to(&self, other: &Sequence, phase: f64) -> f64 {
        if self.knots.is_empty() || self.node == other.node {
            return phase;
        }
        let cycle = (phase - self.knots[0]).floor();
        let local = phase - cycle;
        let index = self
            .knots
            .partition_point(|v| *v <= local)
            .saturating_sub(1)
            .min(self.knots.len() - 2);
        let a = &self.knots[index..];
        let b = &other.knots[index..];
        cycle + b[0] + (local - a[0]) / (a[1] - a[0]) * (b[1] - b[0])
    }
}

pub(super) struct Group {
    members: Vec<usize>,
}
pub(super) fn compile(sequences: &mut [Sequence]) -> Result<Vec<Group>> {
    let mut groups = Vec::<Group>::new();
    let mut names = HashMap::new();
    for (i, s) in sequences.iter().enumerate() {
        s.validate()?;
        let group = s.timeline.group.as_ref().map_or(groups.len(), |name| {
            *names.entry(name.clone()).or_insert(groups.len())
        });
        if group == groups.len() {
            groups.push(Group {
                members: Vec::new(),
            });
        }
        groups[group].members.push(i);
    }
    for group in &groups {
        if group.members.len() < 2 {
            continue;
        }
        let common: Vec<_> = sequences[group.members[0]]
            .timeline
            .markers
            .iter()
            .filter(|m| {
                group.members.iter().all(|&i| {
                    sequences[i]
                        .timeline
                        .markers
                        .iter()
                        .any(|p| p.name == m.name)
                })
            })
            .map(|m| m.name.clone())
            .collect();
        if common.is_empty() {
            continue;
        }
        for &i in &group.members {
            let seq = &mut sequences[i];
            for name in &common {
                let t = seq
                    .timeline
                    .markers
                    .iter()
                    .find(|m| &m.name == name)
                    .unwrap()
                    .phase;
                let t = if seq.knots.last().is_some_and(|&k| k >= t) {
                    t + 1.
                } else {
                    t
                };
                ensure!(
                    seq.knots
                        .last()
                        .is_none_or(|&k| k < t && t < seq.knots[0] + 1.),
                    "incompatible marker order within sync group"
                );
                seq.knots.push(t);
            }
            seq.knots.push(seq.knots[0] + 1.);
        }
    }
    Ok(groups)
}

#[derive(Default, Clone, Debug)]
struct Cursor {
    leader: Option<usize>,
    phase: f64,
}

#[derive(Default, Clone, Debug)]
pub(super) struct Clocks {
    groups: Vec<Cursor>,
    pub states: Vec<SequenceState>,
    pub serial: u64,
    pub controls: Vec<super::operation::Control>,
    // Retain names independently of the graph to close windows even on a hot swap.
    windows: Vec<(usize, usize, Arc<str>, Arc<str>)>,
    pub events: Vec<AnimationNotify>,
    pub dropped: u64,
}

// A handoff inherits the previous endpoint, including its instant events.
// Stateful windows still close and reopen on the newly selected source.
#[derive(PartialEq, Eq)]
enum Entry {
    Start,
    Handoff,
    Continuing,
}

impl Clocks {
    const MAX_EVENTS: usize = 1024;
    pub(super) fn emit(
        &mut self,
        node: &Arc<str>,
        name: &Arc<str>,
        kind: NotifyKind,
        fraction: f32,
    ) {
        if self.events.len() < Self::MAX_EVENTS {
            self.events.push(AnimationNotify {
                serial: 0,
                step_id: None,
                layer: None,
                node: node.clone(),
                name: name.clone(),
                kind,
                fraction,
            });
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
    pub(super) fn forward(&mut self, child: &Self, layer: super::LayerId) {
        for notify in &child.events {
            let first = self.events.len();
            self.emit(&notify.node, &notify.name, notify.kind, notify.fraction);
            if let Some(event) = self.events.get_mut(first) {
                event.layer = Some(layer);
            }
        }
    }
    fn close(&mut self, group: Option<usize>) {
        for i in (0..self.windows.len()).rev() {
            if group.is_none_or(|g| self.windows[i].0 == g) {
                let (_, _, node, name) = self.windows.swap_remove(i);
                self.emit(&node, &name, NotifyKind::End, 0.);
            }
        }
    }
    pub fn has_open_window(&self, name: &str) -> bool {
        self.windows.iter().any(|(_, _, _, w)| w.as_ref() == name)
    }

    pub fn reset(&mut self) {
        self.close(None);
        self.states.clear();
        self.groups.clear();
        self.controls.clear();
    }
    pub fn footsteps<'a>(
        &mut self,
        node: &Arc<str>,
        names: &[Arc<str>; 2],
        poses: impl Iterator<Item = &'a crate::motion_bank::MotionPose>,
        mirrored: bool,
        subframe: f32,
        advance: f32,
    ) {
        // The first pose is the previous sample. Never walk the skipped
        // portion between a search cut and its destination.
        let mut poses = poses;
        let Some(mut prev) = poses.next() else {
            return;
        };
        for (i, next) in poses.enumerate() {
            let t = ((i as f32 + 1. - subframe) / advance).clamp(0., 1.);
            for (foot, name) in names.iter().enumerate() {
                let source = foot ^ usize::from(mirrored);
                if !prev.planted[source] && next.planted[source] {
                    self.emit(node, name, NotifyKind::Instant, t);
                }
            }
            prev = next;
        }
    }
    pub fn finish(&mut self) {
        if self.events.len() > 1 {
            self.events
                .sort_by(|a, b| a.fraction.total_cmp(&b.fraction));
        }
        for event in &mut self.events {
            self.serial = self.serial.wrapping_add(1);
            event.serial = self.serial;
        }
    }

    pub fn update(&mut self, graph: &super::EvaluationGraph, weights: &[f32], delta_frames: f64) {
        self.states
            .resize(graph.sequences.len(), SequenceState::default());
        self.groups.resize_with(graph.groups.len(), Cursor::default);
        for g in 0..graph.groups.len() {
            self.update_group(graph, g, weights, delta_frames);
        }
    }

    fn select_group_leader(
        &self,
        sequences: &[Sequence],
        members: &[usize],
        weights: &[f32],
        prev: Option<usize>,
    ) -> Option<usize> {
        let rank = |i: usize| {
            let s = &sequences[i];
            let priority = self
                .controls
                .get(i)
                .and_then(|c| c.priority)
                .unwrap_or(s.timeline.priority);
            // A completed one-shot yields leadership to a running player.
            (
                !self.states[i].finished,
                priority,
                weights[s.node],
                Some(i) == prev,
            )
        };
        let mut leader = None;
        for &i in members {
            if weights[sequences[i].node] > 0. && leader.is_none_or(|other| rank(i) > rank(other)) {
                leader = Some(i);
            }
        }
        leader
    }

    fn update_group(
        &mut self,
        graph: &super::EvaluationGraph,
        g: usize,
        weights: &[f32],
        delta_frames: f64,
    ) {
        let sequences = &graph.sequences;
        let group = &graph.groups[g];
        let prev = self.groups[g].leader;
        let leader = self.select_group_leader(sequences, &group.members, weights, prev);
        if prev != leader {
            self.close(Some(g));
        }
        let Some(id) = leader else {
            self.groups[g] = Cursor::default();
            for &i in &group.members {
                self.states[i] = sequences[i].inactive();
            }
            return;
        };
        let s = &sequences[id];
        let old = if self.states[id].active {
            self.states[id].phase
        } else if let Some(p) = prev {
            sequences[p].map_to(s, self.groups[g].phase).rem_euclid(1.)
        } else {
            0.
        };
        let speed = self.controls.get(id).and_then(|c| c.rate).unwrap_or(s.rate);
        let span = s.span();
        let advance = if prev.is_none() || span == 0. {
            0.
        } else {
            delta_frames * speed as f64 / span
        };
        let end = if s.looping {
            old + advance
        } else if span == 0. {
            1.
        } else {
            (old + advance).min(1.)
        };
        for &member in &group.members {
            let seq = &sequences[member];
            let previous = self.states[member];
            if weights[seq.node] <= 0. {
                self.states[member] = seq.inactive();
                continue;
            }
            let mapped = if member == id {
                end
            } else {
                // Map the interval before wrapping. A one-shot follower must
                // never restart just because its leader crossed a seam.
                let from = s.map_to(seq, old);
                let to = s.map_to(seq, end);
                let start = if previous.active {
                    previous.phase
                } else {
                    from.rem_euclid(1.)
                };
                start + (to - from).max(0.)
            };
            let finished = !seq.looping && (mapped >= 1. || previous.finished || seq.len == 1);
            let phase = if finished { 1. } else { mapped.rem_euclid(1.) };
            self.states[member] = SequenceState {
                active: true,
                looping: seq.looping,
                leader: member == id,
                frame: phase * seq.span(),
                phase,
                finished,
                just_finished: finished && !previous.finished,
                loops_this_update: if seq.looping {
                    mapped.floor() as u64
                } else {
                    0
                },
            };
        }
        self.groups[g] = Cursor {
            leader,
            phase: self.states[id].phase,
        };
        let entry = match prev {
            None => Entry::Start,
            Some(p) if p != id => Entry::Handoff,
            _ => Entry::Continuing,
        };
        self.deliver(
            g,
            &graph.nodes[s.node].name,
            s,
            Interval {
                entry,
                old,
                end,
                advance,
            },
        );
    }

    fn deliver(&mut self, g: usize, node: &Arc<str>, seq: &Sequence, interval: Interval) {
        let Interval {
            entry,
            old,
            end,
            advance,
        } = interval;
        for (i, event) in seq.timeline.notifies.iter().enumerate() {
            if entry == Entry::Start && event.end.is_none() && old == event.phase {
                self.emit(node, &event.name, NotifyKind::Instant, 0.);
            }
            // A wrapping window in a non-looping override closes at the end.
            let until = event.end.map(|e| {
                if !seq.looping && e < event.phase {
                    1.
                } else {
                    e
                }
            });
            let inside = |t: f64| {
                until.is_some_and(|e| {
                    if e > event.phase {
                        t >= event.phase && t < e
                    } else {
                        t >= event.phase || t < e
                    }
                })
            };
            if entry != Entry::Continuing && inside(old) {
                self.emit(node, &event.name, NotifyKind::Begin, 0.);
            }
            let begin = if until.is_some() {
                NotifyKind::Begin
            } else {
                NotifyKind::Instant
            };
            for (phase, kind) in [(Some(event.phase), begin), (until, NotifyKind::End)] {
                let Some(phase) = phase else {
                    continue;
                };
                if !seq.looping && phase <= old {
                    continue;
                }
                let first = phase + f64::from(phase <= old);
                if first > end {
                    continue;
                }
                let count = if seq.looping {
                    ((end - first).floor() + 1.) as usize
                } else {
                    1
                };
                let available = Self::MAX_EVENTS - self.events.len();
                for cycle in 0..count.min(available) {
                    // Use the whole submitted interval, not the clipped portion.
                    let fraction = if advance == 0. {
                        0.
                    } else {
                        ((first + cycle as f64 - old) / advance).clamp(0., 1.) as f32
                    };
                    self.emit(node, &event.name, kind, fraction);
                }
                self.dropped = self
                    .dropped
                    .saturating_add(count.saturating_sub(available) as u64);
            }
            if until.is_some() {
                let existing = self.windows.iter().position(|w| (w.0, w.1) == (g, i));
                if inside(if seq.looping { end.rem_euclid(1.) } else { end }) {
                    if existing.is_none() {
                        self.windows.push((g, i, node.clone(), event.name.clone()));
                    }
                } else if let Some(index) = existing {
                    self.windows.swap_remove(index);
                }
            }
        }
    }
}

struct Interval {
    entry: Entry,
    old: f64,
    end: f64,
    advance: f64,
}
impl Sequence {
    fn inactive(&self) -> SequenceState {
        SequenceState {
            looping: self.looping,
            ..Default::default()
        }
    }
}
