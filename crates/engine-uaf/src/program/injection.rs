//! Named runtime `InjectionSite` (`op: "injection_site"`, mirrors UE6 `FUAFInjectionSite`):
//! allows gameplay systems to mount arbitrary compiled sub-graphs or clips dynamically into
//! a named graph slot and eject or replace them cleanly with `DeadBlend` decay.

use super::*;
use anyhow::{Context, Result, ensure};
use engine_core::EntityId;
use std::sync::Arc;

/// Compiled injection-site descriptor inside an [`EvaluationGraph`].
pub(super) struct SiteNode {
    pub site: Arc<str>,
    pub node: usize,
    pub mask: Mask,
    pub additive: bool,
    pub default_blend_in_s: f32,
    pub default_blend_out_s: f32,
}

/// Stable handle returned when mounting a runtime injection into a site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InjectionId {
    actor: EntityId,
    graph: u64,
    site: usize,
    serial: u64,
}

/// Read-only inspection view of an active site injection.
pub struct InjectionView<'a> {
    pub id: InjectionId,
    pub site: &'a str,
    pub weight: f32,
    pub leaving: bool,
    pub clip_name: Option<&'a str>,
}

#[derive(Clone)]
pub(super) enum InjectedSource {
    Subgraph {
        graph: Arc<EvaluationGraph>,
        instance: Box<UafInstance>,
    },
    Clip {
        name: Arc<str>,
        start: usize,
        len: usize,
        looping: bool,
        rate: f32,
        frame: f64,
        pose: CompactPose,
        prev_pose: CompactPose,
        prev_dt: f32,
    },
}

impl std::fmt::Debug for InjectedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Subgraph { graph, .. } => f
                .debug_struct("Subgraph")
                .field("graph_id", &graph.id)
                .finish(),
            Self::Clip {
                name, start, len, ..
            } => f
                .debug_struct("Clip")
                .field("name", name)
                .field("start", start)
                .field("len", len)
                .finish(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ActiveSlot {
    pub id: InjectionId,
    pub source: Option<InjectedSource>,
    pub weight: f32,
    pub blend_in_s: f32,
    pub blend_out_s: f32,
    pub elapsed: f32,
    pub leaving: bool,
    /// Optional `DeadBlend` capture seeded on replacement or ejection for pop-free decay.
    pub dead_blend: Option<Box<transition::Capture>>,
    pub dead_elapsed: f32,
    pub dead_duration: f32,
}

impl ActiveSlot {
    pub(super) fn is_live(&self) -> bool {
        self.source.is_some() || self.dead_blend.is_some()
    }
}

#[derive(Default, Clone, Debug)]
pub(super) struct State {
    serial: u64,
    pub slots: Vec<Option<ActiveSlot>>,
}

impl State {
    pub fn ensure_len(&mut self, len: usize) {
        if self.slots.len() < len {
            self.slots.resize_with(len, || None);
        }
    }

    pub fn update(
        &mut self,
        graph: &EvaluationGraph,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        active: &NodeSet,
        parent_clocks: &mut timeline::Clocks,
    ) -> bool {
        let mut refresh = false;
        let dt = ctx.dt.max(0.0);
        for (site_idx, slot_opt) in self.slots.iter_mut().enumerate() {
            let Some(slot) = slot_opt.as_mut() else {
                continue;
            };
            let Some(site_def) = graph.injection_sites.get(site_idx) else {
                *slot_opt = None;
                continue;
            };
            if slot.id.graph != graph.id || !active.contains(site_def.node) {
                *slot_opt = None;
                refresh = true;
                continue;
            }
            if slot.dead_blend.is_some() {
                slot.dead_elapsed += dt;
                refresh = true;
                if slot.dead_duration <= 1e-4 || slot.dead_elapsed >= slot.dead_duration {
                    slot.dead_blend = None;
                    slot.dead_elapsed = 0.0;
                    slot.dead_duration = 0.0;
                }
            }
            if slot.source.is_some() {
                slot.elapsed += dt;
                if slot.leaving {
                    let dur = slot.blend_out_s;
                    if dur <= 1e-4 || slot.elapsed >= dur {
                        slot.source = None;
                        slot.weight = 0.0;
                        refresh = true;
                    } else {
                        slot.weight = 1.0 - crate::smoothstep(slot.elapsed / dur);
                        refresh = true;
                    }
                } else {
                    let dur = slot.blend_in_s;
                    let prev_w = slot.weight;
                    slot.weight = if dur <= 1e-4 {
                        1.0
                    } else {
                        crate::smoothstep((slot.elapsed / dur).clamp(0.0, 1.0))
                    };
                    if (slot.weight - prev_w).abs() > 1e-5 {
                        refresh = true;
                    }
                }
                if let Some(src) = slot.source.as_mut() {
                    match src {
                        InjectedSource::Subgraph {
                            graph: sub_graph,
                            instance,
                        } => {
                            let prev_dropped = instance.program.clocks.dropped;
                            refresh |= sub_graph.update(stack, ctx, instance);
                            let newly_dropped =
                                instance.program.clocks.dropped.saturating_sub(prev_dropped);
                            parent_clocks.dropped =
                                parent_clocks.dropped.saturating_add(newly_dropped);
                        }
                        InjectedSource::Clip {
                            len,
                            looping,
                            rate,
                            frame,
                            ..
                        } => {
                            let step = f64::from(dt * ctx.bank.fps * (*rate));
                            let next = *frame + step;
                            if *looping {
                                *frame = next.rem_euclid((*len).max(1) as f64);
                            } else {
                                let max_f = len.saturating_sub(1) as f64;
                                *frame = next.min(max_f);
                                if *frame >= max_f && !slot.leaving {
                                    slot.leaving = true;
                                    slot.elapsed = 0.0;
                                }
                            }
                            refresh = true;
                        }
                    }
                }
            }
            if !slot.is_live() {
                *slot_opt = None;
            }
        }
        refresh
    }
}

fn capture_source_dead_blend(
    source: &InjectedSource,
    duration_s: f32,
) -> Option<Box<transition::Capture>> {
    match source {
        InjectedSource::Subgraph { instance, .. } => transition::Capture::from_two_poses(
            &instance.prev_pose,
            &instance.current_pose,
            instance.prev_dt,
            duration_s,
        ),
        InjectedSource::Clip {
            prev_pose,
            pose,
            prev_dt,
            ..
        } => transition::Capture::from_two_poses(prev_pose, pose, *prev_dt, duration_s),
    }
}

impl EvaluationGraph {
    fn find_injection_site(&self, site: &str) -> Result<(usize, &SiteNode)> {
        self.injection_sites
            .iter()
            .enumerate()
            .find(|(_, s)| s.site.as_ref() == site)
            .with_context(|| format!("unknown injection_site '{site}'"))
    }

    /// Mount an arbitrary compiled sub-graph into named `InjectionSite` `site`.
    /// Replaces any existing active injection smoothly via `DeadBlend` capture.
    pub fn inject_subgraph(
        &self,
        actor: &mut UafInstance,
        site: &str,
        subgraph: Arc<EvaluationGraph>,
        blend_in_s: Option<f32>,
    ) -> Result<InjectionId> {
        let (site_idx, def) = self.find_injection_site(site)?;
        let blend_in = blend_in_s.unwrap_or(def.default_blend_in_s);
        ensure!(
            blend_in.is_finite() && blend_in >= 0.0,
            "invalid injection blend_in_s"
        );
        let mut child = Box::new(UafInstance::new_layer(
            actor.entity,
            actor.phase_offset,
            actor.upper_body_overlay,
        ));
        child.mirrored = actor.mirrored;
        child.playback_speed = actor.playback_speed;
        let state = actor
            .program
            .injections
            .get_or_insert_with(Default::default);
        state.ensure_len(self.injection_sites.len());
        state.serial = state
            .serial
            .checked_add(1)
            .context("injection serial exhausted")?;
        let id = InjectionId {
            actor: actor.entity,
            graph: self.id,
            site: site_idx,
            serial: state.serial,
        };
        let dead_blend = state.slots[site_idx]
            .as_ref()
            .and_then(|old| old.source.as_ref())
            .and_then(|src| capture_source_dead_blend(src, blend_in.max(0.12)));
        let dead_duration = if dead_blend.is_some() {
            blend_in.max(0.12)
        } else {
            0.0
        };
        state.slots[site_idx] = Some(ActiveSlot {
            id,
            source: Some(InjectedSource::Subgraph {
                graph: subgraph,
                instance: child,
            }),
            weight: if blend_in <= 1e-4 { 1.0 } else { 0.0 },
            blend_in_s: blend_in,
            blend_out_s: def.default_blend_out_s,
            elapsed: 0.0,
            leaving: false,
            dead_blend,
            dead_elapsed: 0.0,
            dead_duration,
        });
        Ok(id)
    }

    /// Lightweight clip-montage injection into named `InjectionSite` `site` with zero JSON
    /// compilation overhead.
    pub fn inject_clip(
        &self,
        actor: &mut UafInstance,
        site: &str,
        clip_name: &str,
        bank: &crate::MotionBank,
        looping: bool,
        blend_in_s: Option<f32>,
    ) -> Result<InjectionId> {
        let (site_idx, def) = self.find_injection_site(site)?;
        let blend_in = blend_in_s.unwrap_or(def.default_blend_in_s);
        ensure!(
            blend_in.is_finite() && blend_in >= 0.0,
            "invalid injection blend_in_s"
        );
        let (range, _) = bank
            .clips()
            .iter()
            .find(|(r, name)| name == clip_name && !r.is_empty())
            .with_context(|| format!("unknown clip '{clip_name}' for injection_site '{site}'"))?;
        let state = actor
            .program
            .injections
            .get_or_insert_with(Default::default);
        state.ensure_len(self.injection_sites.len());
        state.serial = state
            .serial
            .checked_add(1)
            .context("injection serial exhausted")?;
        let id = InjectionId {
            actor: actor.entity,
            graph: self.id,
            site: site_idx,
            serial: state.serial,
        };
        let dead_blend = state.slots[site_idx]
            .as_ref()
            .and_then(|old| old.source.as_ref())
            .and_then(|src| capture_source_dead_blend(src, blend_in.max(0.12)));
        let dead_duration = if dead_blend.is_some() {
            blend_in.max(0.12)
        } else {
            0.0
        };
        let bones = bank.bone_names.len();
        state.slots[site_idx] = Some(ActiveSlot {
            id,
            source: Some(InjectedSource::Clip {
                name: Arc::from(clip_name),
                start: range.start,
                len: range.len(),
                looping,
                rate: 1.0,
                frame: 0.0,
                pose: CompactPose::identity(bones),
                prev_pose: CompactPose::identity(bones),
                prev_dt: 1.0 / 60.0,
            }),
            weight: if blend_in <= 1e-4 { 1.0 } else { 0.0 },
            blend_in_s: blend_in,
            blend_out_s: def.default_blend_out_s,
            elapsed: 0.0,
            leaving: false,
            dead_blend,
            dead_elapsed: 0.0,
            dead_duration,
        });
        Ok(id)
    }

    /// Eject the currently mounted injection at `site`, smoothly fading/DeadBlending back to
    /// the site's base input over `blend_out_s` (defaults to the site's configured `blend_out_s`).
    pub fn eject_site(
        &self,
        actor: &mut UafInstance,
        site: &str,
        blend_out_s: Option<f32>,
    ) -> bool {
        let Ok((site_idx, def)) = self.find_injection_site(site) else {
            return false;
        };
        let Some(state) = actor.program.injections.as_mut() else {
            return false;
        };
        let Some(Some(slot)) = state.slots.get_mut(site_idx) else {
            return false;
        };
        let dur = blend_out_s.unwrap_or(def.default_blend_out_s).max(0.0);
        if dur > 1e-4
            && let Some(src) = slot.source.take()
            && let Some(capture) = capture_source_dead_blend(&src, dur)
        {
            slot.dead_blend = Some(capture);
            slot.dead_elapsed = 0.0;
            slot.dead_duration = dur;
            slot.leaving = true;
            slot.weight = 0.0;
            return true;
        }
        slot.blend_out_s = dur;
        slot.leaving = true;
        slot.elapsed = 0.0;
        true
    }

    /// Inspect the active runtime injection mounted at `site`, if any.
    pub fn active_injection<'a>(
        &'a self,
        actor: &'a UafInstance,
        site: &str,
    ) -> Option<InjectionView<'a>> {
        let (site_idx, def) = self.find_injection_site(site).ok()?;
        let slot = actor
            .program
            .injections
            .as_ref()?
            .slots
            .get(site_idx)?
            .as_ref()?;
        if !slot.is_live() {
            return None;
        }
        let clip_name = match slot.source.as_ref() {
            Some(InjectedSource::Clip { name, .. }) => Some(name.as_ref()),
            _ => None,
        };
        Some(InjectionView {
            id: slot.id,
            site: &def.site,
            weight: slot.weight,
            leaving: slot.leaving,
            clip_name,
        })
    }
}
