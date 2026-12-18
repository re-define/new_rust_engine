//! Marker-relative phase synchronization and event delivery in Update.
//! One leader per group advances time and emits events, independent of pose cadence.
use super::Node;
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

pub(super) struct Sequence {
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
                    && valid(n.phase)
                    && n.end.is_none_or(|e| valid(e) && e != n.phase),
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
    pub frames: Vec<f64>,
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
                node: node.clone(),
                name: name.clone(),
                kind,
                fraction,
            });
        } else {
            self.dropped = self.dropped.saturating_add(1);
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
    pub fn reset(&mut self) {
        self.close(None);
        self.frames.clear();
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
    }
    pub fn update(&mut self, graph: &super::EvaluationGraph, weights: &[f32], delta_frames: f64) {
        let sequences = &graph.sequences;
        self.frames.resize(sequences.len(), 0.);
        self.groups.resize_with(graph.groups.len(), Cursor::default);
        for (g, group) in graph.groups.iter().enumerate() {
            let prev = self.groups[g].leader;
            let mut leader = None::<usize>;
            let priority = |i: usize| {
                self.controls
                    .get(i)
                    .and_then(|c| c.priority)
                    .unwrap_or(sequences[i].timeline.priority)
            };
            for &i in &group.members {
                let s = &sequences[i];
                if weights[s.node] == 0. {
                    continue;
                }
                // Priority, contribution, incumbent, then stable declaration order.
                if leader.is_none_or(|a| {
                    let other = &sequences[a];
                    (priority(i), weights[s.node], Some(i) == prev)
                        > (priority(a), weights[other.node], Some(a) == prev)
                }) {
                    leader = Some(i);
                }
            }
            if prev != leader {
                self.close(Some(g));
            }
            let Some(id) = leader else {
                self.groups[g] = Cursor::default();
                continue;
            };
            let s = &sequences[id];
            let old = prev.map_or(0., |p| {
                sequences[p].map_to(s, self.groups[g].phase).rem_euclid(1.)
            });
            let advance = if prev.is_none() {
                0.
            } else {
                delta_frames * self.controls.get(id).and_then(|c| c.rate).unwrap_or(s.rate) as f64
                    / s.len as f64
            };
            let end = old + advance;
            for &member in &group.members {
                let seq = &sequences[member];
                if weights[seq.node] > 0. {
                    self.frames[member] = s.map_to(seq, end).rem_euclid(1.) * seq.len as f64;
                }
            }
            self.groups[g] = Cursor {
                leader,
                phase: end.rem_euclid(1.),
            };
            self.deliver(
                g,
                &graph.nodes[s.node],
                &s.timeline,
                match prev {
                    None => Entry::Start,
                    Some(old) if old != id => Entry::Handoff,
                    _ => Entry::Continuing,
                },
                old,
                end,
            );
        }
    }

    fn deliver(
        &mut self,
        g: usize,
        node: &Node,
        track: &Timeline,
        entry: Entry,
        old: f64,
        end: f64,
    ) {
        for (i, event) in track.notifies.iter().enumerate() {
            let mut notify = |kind, fraction| {
                self.emit(&node.name, &event.name, kind, fraction);
            };
            if entry == Entry::Start && event.end.is_none() && old == event.phase {
                notify(NotifyKind::Instant, 0.);
            }
            let inside = |t: f64| {
                event.end.is_some_and(|e| {
                    if e > event.phase {
                        t >= event.phase && t < e
                    } else {
                        t >= event.phase || t < e
                    }
                })
            };
            if entry != Entry::Continuing && inside(old) {
                notify(NotifyKind::Begin, 0.);
            }
            // Half-open interval (old,end]. Loop over actual crossings, including
            // multiple wraps. Bound work for malformed deltas and report overflow.
            for (phase, kind) in [
                (
                    Some(event.phase),
                    if event.end.is_some() {
                        NotifyKind::Begin
                    } else {
                        NotifyKind::Instant
                    },
                ),
                (event.end, NotifyKind::End),
            ] {
                let Some(phase) = phase else { continue };
                let first = phase + f64::from(phase <= old);
                if first > end {
                    continue;
                }
                let count = ((end - first).floor() + 1.) as usize;
                let available = Self::MAX_EVENTS - self.events.len();
                for cycle in 0..count.min(available) {
                    let fraction = ((first + cycle as f64 - old) / (end - old)) as f32;
                    self.emit(&node.name, &event.name, kind, fraction);
                }
                self.dropped = self
                    .dropped
                    .saturating_add(count.saturating_sub(available) as u64);
            }
            if event.end.is_some() {
                let existing = self.windows.iter().position(|w| (w.0, w.1) == (g, i));
                if inside(end.rem_euclid(1.)) {
                    if existing.is_none() {
                        self.windows
                            .push((g, i, node.name.clone(), event.name.clone()));
                    }
                } else if let Some(index) = existing {
                    self.windows.swap_remove(index);
                }
            }
        }
    }
}
