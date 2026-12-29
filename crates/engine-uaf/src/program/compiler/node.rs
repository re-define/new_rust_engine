//! Per-node compilation pass lowering `spec::NamedNode` entries into graph tables.

use super::branch_nodes::ProxyPlayerInputs;
use super::{
    Branch, Definition, GraphCompileEnv, InteractionAlignNode, Layer, Mask, Modifier, NamedNode,
    Node, Op, Parameter, PoseHistoryNode, Weight, WeightSpec, dynamic, is_unit_weight, operation,
    parameters, registry, slot, timeline, values,
};
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, sync::Arc};

pub(super) fn link_edge(
    handles: &HashMap<String, usize>,
    edges: &mut Vec<usize>,
    parents: &mut [usize],
    parent_id: &str,
    name: &str,
) -> Result<usize> {
    let id = *handles
        .get(name)
        .with_context(|| format!("{parent_id} references missing input {name}"))?;
    edges.push(id);
    parents[id] += 1;
    Ok(id)
}

pub(super) struct GraphBuilder<'a> {
    pub env: GraphCompileEnv<'a>,
    pub schema: Arc<values::Schema>,
    pub(super) handles: &'a HashMap<String, usize>,
    mask_ids: &'a HashMap<String, Option<Mask>>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Vec<usize>>,
    pub parents: Vec<usize>,
    pub layers: Vec<Layer>,
    pub stacks: Vec<dynamic::Stack>,
    pub sequences: Vec<timeline::Sequence>,
    pub layout: parameters::Layout,
    pub operations: Vec<operation::Operation>,
    pub branches: Vec<Branch>,
    pub bindings: Vec<registry::Binding>,
    pub state_size: usize,
    pub matching: Vec<usize>,
    pub feet: Option<usize>,
    pub slots: usize,
    pub has_inertialization: bool,
    pub footsteps: Option<(usize, [Arc<str>; 2])>,
    pub history_nodes: Vec<PoseHistoryNode>,
    pub align_nodes: Vec<InteractionAlignNode>,
    pub offset_root_nodes: Vec<crate::OffsetRootBoneConfig>,
    pub steering_nodes: Vec<crate::SteeringConfig>,
    pub strafe_nodes: Vec<crate::StrafeWarpingConfig>,
    pub injection_sites: Vec<super::injection::SiteNode>,
}

impl<'a> GraphBuilder<'a> {
    pub fn new(
        n: usize,
        env: GraphCompileEnv<'a>,
        schema: Arc<values::Schema>,
        handles: &'a HashMap<String, usize>,
        mask_ids: &'a HashMap<String, Option<Mask>>,
        layout: parameters::Layout,
    ) -> Self {
        Self {
            env,
            schema,
            handles,
            mask_ids,
            nodes: Vec::with_capacity(n),
            edges: vec![Vec::new(); n],
            parents: vec![0; n],
            layers: Vec::new(),
            stacks: Vec::new(),
            sequences: Vec::new(),
            layout,
            operations: Vec::new(),
            branches: Vec::new(),
            bindings: Vec::new(),
            state_size: 0,
            matching: Vec::new(),
            feet: None,
            slots: 0,
            has_inertialization: false,
            footsteps: None,
            history_nodes: Vec::new(),
            align_nodes: Vec::new(),
            offset_root_nodes: Vec::new(),
            steering_nodes: Vec::new(),
            strafe_nodes: Vec::new(),
            injection_sites: Vec::new(),
        }
    }

    pub(super) fn resolve_mask(&self, mask: Option<&str>) -> Result<Option<Mask>> {
        Ok(match mask {
            None | Some("full_body") => Some(Mask::FullBody),
            Some("upper_body") => Some(Mask::UpperBody),
            Some(m) => *self
                .mask_ids
                .get(m)
                .with_context(|| format!("unknown pose mask {m}"))?,
        })
    }

    pub(super) fn link_child(
        &mut self,
        parent_idx: usize,
        parent_id: &str,
        name: &str,
    ) -> Result<usize> {
        link_edge(
            self.handles,
            &mut self.edges[parent_idx],
            &mut self.parents,
            parent_id,
            name,
        )
    }

    pub(super) fn compile_layer(
        &mut self,
        node_id: &str,
        input: usize,
        weight: WeightSpec,
        mask: Option<String>,
        additive: bool,
        rotation_space: crate::BlendRotationSpace,
    ) -> Result<Layer> {
        let weight = match weight {
            WeightSpec::Fixed(w) => Weight::Fixed(w),
            WeightSpec::Bound(s) => Weight::Bound(s),
            WeightSpec::Pin { parameter } => {
                Weight::Pin(self.layout.parameter(&parameter, Parameter::Float(0.))?)
            }
        };
        if let Weight::Fixed(w) = weight {
            ensure!(is_unit_weight(&w), "invalid blend weight for {node_id}");
        }
        let mask = self.resolve_mask(mask.as_deref())?;
        Ok(Layer {
            input,
            additive,
            weight: if mask.is_none() {
                Weight::Fixed(0.)
            } else {
                weight
            },
            mask: mask.unwrap_or(Mask::FullBody),
            rotation_space,
        })
    }

    pub fn compile_node(&mut self, index: usize, node: NamedNode) -> Result<()> {
        let trait_start = self.bindings.len();
        for spec in &node.traits {
            self.bindings.push(
                self.env
                    .registry
                    .bind(
                        index,
                        trait_start,
                        spec,
                        self.env.bones,
                        &mut self.state_size,
                    )
                    .with_context(|| format!("node {}", node.id))?,
            );
        }

        use Definition::*;
        let node_id = node.id;
        let op = match node.op {
            Operation {
                name,
                inputs,
                params,
            } => {
                let inputs = inputs
                    .iter()
                    .map(|input| self.link_child(index, &node_id, input))
                    .collect::<Result<Vec<_>>>()?;
                self.operations.push(
                    self.env
                        .registry
                        .operations
                        .compile(&name, params, inputs, self.env.bones, &self.schema)
                        .with_context(|| format!("operation on {node_id}"))?,
                );
                Op::Operation(self.operations.len() - 1)
            }
            Alias { input } => Op::Decorate(self.link_child(index, &node_id, &input)?),
            GraphInput { .. } | Subgraph { .. } => {
                anyhow::bail!("unresolved graph input on {node_id}")
            }
            Slot { fallback, options } => self.compile_slot(index, &node_id, fallback, options)?,
            Chooser {
                fallback,
                rows,
                frequency,
                selection_mode,
                blend_s,
                curve,
                method,
                rotation_space,
            } => self.compile_chooser(
                index,
                &node_id,
                fallback,
                rows,
                slot::ChooserConfig {
                    frequency,
                    selection_mode,
                    blend_s,
                    curve,
                    method,
                    rotation_space,
                },
            )?,
            ProxyPlayer {
                key,
                fallback,
                options,
                frequency,
                blend_s,
                curve,
                method,
                rotation_space,
            } => self.compile_proxy_player(
                index,
                &node_id,
                ProxyPlayerInputs {
                    key,
                    fallback,
                    options,
                    frequency,
                    blend_s,
                    curve,
                    method,
                    rotation_space,
                },
            )?,
            PoseHistory {
                input,
                pose_count,
                sampling_interval_s,
                collected_bones,
                collected_curves,
                root_bone_recovery_time_s,
            } => self.compile_pose_history(
                index,
                &node_id,
                input,
                PoseHistoryInputs {
                    pose_count,
                    sampling_interval_s,
                    collected_bones,
                    collected_curves,
                    root_bone_recovery_time_s,
                },
            )?,
            InteractionAlign {
                input,
                blend_duration_s,
                curve,
                warp_translation,
                warp_rotation,
                max_translation_speed,
                max_rotation_speed_rad,
            } => self.compile_interaction_align(
                index,
                &node_id,
                input,
                InteractionAlignNode {
                    blend_duration_s,
                    curve,
                    warp_translation,
                    warp_rotation,
                    max_translation_speed,
                    max_rotation_speed_rad,
                },
            )?,
            Mover { input } => Op::Mover(self.link_child(index, &node_id, &input)?),
            MotionMatch { footsteps: events } => {
                self.matching.push(index);
                if let Some(events) = events {
                    ensure!(
                        self.footsteps.is_none() && events.iter().all(|e| !e.trim().is_empty()),
                        "invalid or duplicate footstep source"
                    );
                    self.footsteps = Some((index, events));
                }
                Op::MotionMatch
            }
            Previous => Op::Previous,
            Reference => Op::Reference,
            Sequence {
                clip,
                loop_mode,
                rate,
                timeline,
                tracks,
            } => self.compile_sequence(
                index,
                &node_id,
                SequenceInputs {
                    clip,
                    loop_mode,
                    rate,
                    timeline,
                    tracks,
                },
            )?,
            Inertialize { input } => {
                self.has_inertialization = true;
                Op::Modify(
                    self.link_child(index, &node_id, &input)?,
                    Modifier::Inertialize,
                )
            }
            FootIk { input } => {
                ensure!(self.feet.is_none(), "use one shared foot_ik node per actor");
                self.feet = Some(index);
                Op::Modify(self.link_child(index, &node_id, &input)?, Modifier::FootIk)
            }
            UpperBody { input } => Op::Modify(
                self.link_child(index, &node_id, &input)?,
                Modifier::UpperBody,
            ),
            Traversal { input } => Op::Traversal(self.link_child(index, &node_id, &input)?),
            DoubleJump { input } => Op::Modify(
                self.link_child(index, &node_id, &input)?,
                Modifier::DoubleJump,
            ),
            Hit { input } => Op::Modify(self.link_child(index, &node_id, &input)?, Modifier::Hit),
            OffsetRootBone { input, config } => {
                let idx = self.offset_root_nodes.len();
                self.offset_root_nodes.push(config);
                Op::OffsetRootBone(self.link_child(index, &node_id, &input)?, idx)
            }
            Steering { input, config } => {
                let idx = self.steering_nodes.len();
                self.steering_nodes.push(config);
                Op::Steering(self.link_child(index, &node_id, &input)?, idx)
            }
            StrafeWarping { input, config } => {
                let idx = self.strafe_nodes.len();
                self.strafe_nodes.push(config);
                Op::StrafeWarping(self.link_child(index, &node_id, &input)?, idx)
            }
            InjectionSite {
                input,
                site,
                mask,
                additive,
                blend_in_s,
                blend_out_s,
            } => self.compile_injection_site(
                index,
                &node_id,
                InjectionSiteInputs {
                    input,
                    site,
                    mask,
                    additive,
                    blend_in_s,
                    blend_out_s,
                },
            )?,
            StateMachine {
                entry,
                states,
                transitions,
            }
            | StateTree {
                entry,
                states,
                transitions,
            } => self.compile_state_machine(index, &node_id, entry, states, transitions)?,
            TraitNode { inputs } => {
                self.compile_trait_node(index, &node_id, trait_start, inputs)?
            }
            TraitStack { input } => {
                ensure!(!node.traits.is_empty(), "empty trait stack on {node_id}");
                Op::Decorate(self.link_child(index, &node_id, &input)?)
            }
            Blend {
                a,
                b,
                weight,
                mask,
                additive,
                rotation_space,
            } => self.compile_blend(
                index,
                &node_id,
                BlendInputs {
                    a,
                    b,
                    weight,
                    mask,
                    additive,
                    rotation_space,
                },
            )?,
            BlendStack {
                base,
                layers: items,
                actions,
                max_active_layers,
            } => {
                self.compile_blend_stack(index, &node_id, base, items, actions, max_active_layers)?
            }
        };
        self.nodes.push(Node {
            name: Arc::from(node_id),
            op,
            cache: None,
            decorators: trait_start..self.bindings.len(),
        });
        Ok(())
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
