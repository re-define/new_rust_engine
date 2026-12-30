//! Pose-leaf, blend, history, alignment, and injection-site compilation on `GraphBuilder`.

use super::node::GraphBuilder;
use super::{
    Definition, InteractionAlignNode, Mask, Op, PoseHistoryNode, WeightSpec, timeline, values,
};
use anyhow::{Context, Result, ensure};
use std::sync::Arc;

impl<'a> GraphBuilder<'a> {
    pub(super) fn compile_pose_node(
        &mut self,
        index: usize,
        node_id: &str,
        op: Definition,
    ) -> Result<Op> {
        match op {
            Definition::Operation {
                name,
                inputs,
                params,
            } => self.compile_operation(index, node_id, name, inputs, params),
            Definition::PoseHistory {
                input,
                pose_count,
                sampling_interval_s,
                collected_bones,
                collected_curves,
                root_bone_recovery_time_s,
            } => self.compile_pose_history(
                index,
                node_id,
                input,
                PoseHistoryInputs {
                    pose_count,
                    sampling_interval_s,
                    collected_bones,
                    collected_curves,
                    root_bone_recovery_time_s,
                },
            ),
            Definition::InteractionAlign {
                input,
                blend_duration_s,
                curve,
                warp_translation,
                warp_rotation,
                max_translation_speed,
                max_rotation_speed_rad,
            } => self.compile_interaction_align(
                index,
                node_id,
                input,
                InteractionAlignNode {
                    blend_duration_s,
                    curve,
                    warp_translation,
                    warp_rotation,
                    max_translation_speed,
                    max_rotation_speed_rad,
                },
            ),
            Definition::Sequence {
                clip,
                loop_mode,
                rate,
                timeline,
                tracks,
            } => self.compile_sequence(
                index,
                node_id,
                SequenceInputs {
                    clip,
                    loop_mode,
                    rate,
                    timeline,
                    tracks,
                },
            ),
            Definition::InjectionSite {
                input,
                site,
                mask,
                additive,
                blend_in_s,
                blend_out_s,
            } => self.compile_injection_site(
                index,
                node_id,
                InjectionSiteInputs {
                    input,
                    site,
                    mask,
                    additive,
                    blend_in_s,
                    blend_out_s,
                },
            ),
            Definition::Blend {
                a,
                b,
                weight,
                mask,
                additive,
                rotation_space,
            } => self.compile_blend(
                index,
                node_id,
                BlendInputs {
                    a,
                    b,
                    weight,
                    mask,
                    additive,
                    rotation_space,
                },
            ),
            _ => unreachable!("compile_pose_node only handles pose/blend/history/injection ops"),
        }
    }

    fn compile_operation(
        &mut self,
        index: usize,
        node_id: &str,
        name: String,
        inputs: Vec<String>,
        params: serde_json::Value,
    ) -> Result<Op> {
        let inputs = inputs
            .iter()
            .map(|input| self.link_child(index, node_id, input))
            .collect::<Result<Vec<_>>>()?;
        self.operations.push(
            self.env
                .registry
                .operations
                .compile(&name, params, inputs, self.env.bones, &self.schema)
                .with_context(|| format!("operation on {node_id}"))?,
        );
        Ok(Op::Operation(self.operations.len() - 1))
    }

    fn compile_pose_history(
        &mut self,
        index: usize,
        node_id: &str,
        input: String,
        spec: PoseHistoryInputs,
    ) -> Result<Op> {
        ensure!(
            (2..=128).contains(&spec.pose_count)
                && spec.sampling_interval_s.is_finite()
                && spec.sampling_interval_s >= 0.
                && spec.root_bone_recovery_time_s.is_finite()
                && spec.root_bone_recovery_time_s >= 0.,
            "invalid pose_history configuration on {node_id}"
        );
        let label_binding = self.env.label_binding();
        let mut bone_indices = Vec::with_capacity(spec.collected_bones.len());
        for b in &spec.collected_bones {
            let i =
                crate::abstract_skeleton::resolve_bone_or_label(label_binding, b, self.env.bones)
                    .with_context(|| {
                    format!("unknown bone or label '{b}' in pose_history {node_id}")
                })?;
            bone_indices.push(i);
        }
        let mut curve_channels = Vec::with_capacity(spec.collected_curves.len());
        for cname in &spec.collected_curves {
            let ch = self.schema.channel::<f32>(cname).with_context(|| {
                format!(
                    "pose_history {node_id} collected_curves references unknown float channel '{cname}'"
                )
            })?;
            curve_channels.push((cname.clone(), ch));
        }
        let idx = self.history_nodes.len();
        self.history_nodes.push(PoseHistoryNode {
            config: crate::PoseHistoryConfig {
                pose_count: spec.pose_count,
                sampling_interval_s: spec.sampling_interval_s,
                collected_bones: bone_indices,
                collected_curves: spec.collected_curves,
                root_bone_recovery_time_s: spec.root_bone_recovery_time_s,
            },
            curve_channels,
        });
        Ok(Op::PoseHistory(
            self.link_child(index, node_id, &input)?,
            idx,
        ))
    }

    fn compile_interaction_align(
        &mut self,
        index: usize,
        node_id: &str,
        input: String,
        align: InteractionAlignNode,
    ) -> Result<Op> {
        ensure!(
            align.blend_duration_s.is_finite()
                && align.blend_duration_s >= 0.
                && align.max_translation_speed.is_finite()
                && align.max_translation_speed >= 0.
                && align.max_rotation_speed_rad.is_finite()
                && align.max_rotation_speed_rad >= 0.,
            "invalid interaction_align settings on {node_id}"
        );
        let idx = self.align_nodes.len();
        self.align_nodes.push(align);
        Ok(Op::InteractionAlign(
            self.link_child(index, node_id, &input)?,
            idx,
        ))
    }

    fn compile_sequence(
        &mut self,
        index: usize,
        node_id: &str,
        spec: SequenceInputs,
    ) -> Result<Op> {
        let (clip_id, (range, _)) = self
            .env
            .clips
            .iter()
            .enumerate()
            .find(|(_, (r, name))| *name == spec.clip && !r.is_empty())
            .with_context(|| format!("{node_id} references unknown clip {}", spec.clip))?;
        let clock = self.sequences.len();
        self.sequences.push(timeline::Sequence {
            node: index,
            start: range.start,
            len: range.len(),
            looping: spec
                .loop_mode
                .resolve(self.env.cycles.get(clip_id).is_some_and(Option::is_some)),
            rate: spec.rate,
            timeline: spec.timeline,
            tracks: values::Track::compile(spec.tracks, &self.schema)?,
            knots: Vec::new(),
        });
        Ok(Op::Sequence(clock))
    }

    fn compile_injection_site(
        &mut self,
        index: usize,
        node_id: &str,
        spec: InjectionSiteInputs,
    ) -> Result<Op> {
        ensure!(
            !spec.site.trim().is_empty()
                && spec.blend_in_s.is_finite()
                && spec.blend_in_s >= 0.0
                && spec.blend_out_s.is_finite()
                && spec.blend_out_s >= 0.0,
            "invalid injection_site '{}' on {node_id}",
            spec.site
        );
        ensure!(
            self.injection_sites
                .iter()
                .all(|s| s.site.as_ref() != spec.site),
            "duplicate injection_site '{}'",
            spec.site
        );
        let resolved_mask = self
            .resolve_mask(spec.mask.as_deref())?
            .unwrap_or(Mask::FullBody);
        let idx = self.injection_sites.len();
        self.injection_sites.push(super::injection::SiteNode {
            site: Arc::from(spec.site),
            node: index,
            mask: resolved_mask,
            additive: spec.additive,
            default_blend_in_s: spec.blend_in_s,
            default_blend_out_s: spec.blend_out_s,
        });
        Ok(Op::InjectionSite(
            self.link_child(index, node_id, &spec.input)?,
            idx,
        ))
    }

    fn compile_blend(&mut self, index: usize, node_id: &str, spec: BlendInputs) -> Result<Op> {
        let base = self.link_child(index, node_id, &spec.a)?;
        let input = if spec.a == spec.b && !spec.additive {
            base
        } else {
            self.link_child(index, node_id, &spec.b)?
        };
        let item = self.compile_layer(
            node_id,
            input,
            spec.weight,
            spec.mask,
            spec.additive,
            spec.rotation_space,
        )?;
        if base == input && !spec.additive {
            Ok(Op::Decorate(base))
        } else {
            self.layers.push(item);
            Ok(Op::Blend {
                dynamic: None,
                base,
                start: self.layers.len() - 1,
                end: self.layers.len(),
            })
        }
    }
}

struct PoseHistoryInputs {
    pose_count: usize,
    sampling_interval_s: f32,
    collected_bones: Vec<String>,
    collected_curves: Vec<String>,
    root_bone_recovery_time_s: f32,
}

struct SequenceInputs {
    clip: String,
    loop_mode: timeline::LoopMode,
    rate: f32,
    timeline: timeline::Timeline,
    tracks: values::Tracks,
}

struct InjectionSiteInputs {
    input: String,
    site: String,
    mask: Option<String>,
    additive: bool,
    blend_in_s: f32,
    blend_out_s: f32,
}

struct BlendInputs {
    a: String,
    b: String,
    weight: WeightSpec,
    mask: Option<String>,
    additive: bool,
    rotation_space: crate::BlendRotationSpace,
}
