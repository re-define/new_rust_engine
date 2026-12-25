//! Per-node compilation pass lowering `spec::NamedNode` entries into graph tables.

use super::{
    Branch, Definition, Driver, EvaluationGraph, GraphCompileEnv, InteractionAlignNode, Layer,
    Mask, Modifier, NamedNode, Node, Op, Parameter, PoseHistoryNode, Weight, WeightSpec, dynamic,
    is_unit_weight, machine, operation, parameters, registry, slot, timeline, values,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

fn link_edge(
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
    handles: &'a HashMap<String, usize>,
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

    fn resolve_mask(&self, mask: Option<&str>) -> Result<Option<Mask>> {
        Ok(match mask {
            None | Some("full_body") => Some(Mask::FullBody),
            Some("upper_body") => Some(Mask::UpperBody),
            Some(m) => *self
                .mask_ids
                .get(m)
                .with_context(|| format!("unknown pose mask {m}"))?,
        })
    }

    fn link_child(&mut self, parent_idx: usize, parent_id: &str, name: &str) -> Result<usize> {
        link_edge(
            self.handles,
            &mut self.edges[parent_idx],
            &mut self.parents,
            parent_id,
            name,
        )
    }

    fn compile_layer(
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
            Slot { fallback, options } => {
                ensure!(!options.is_empty(), "empty graph slot {node_id}");
                let mut inputs = vec![self.link_child(index, &node_id, &fallback)?];
                let mut handles = BTreeMap::new();
                for (key, input) in options {
                    ensure!(!key.trim().is_empty(), "empty slot option");
                    handles.insert(key, inputs.len());
                    inputs.push(self.link_child(index, &node_id, &input)?);
                }
                let driver = Driver::Slot(slot::Slot {
                    request: self.slots,
                    options: handles,
                });
                self.slots += 1;
                self.branches.push(Branch { inputs, driver });
                Op::Branch(self.branches.len() - 1)
            }
            Chooser {
                fallback,
                rows,
                frequency,
                selection_mode,
                blend_s,
                curve,
                method,
                rotation_space,
            } => {
                let mut inputs = vec![self.link_child(index, &node_id, &fallback)?];
                let config = slot::ChooserConfig {
                    frequency,
                    selection_mode,
                    blend_s,
                    curve,
                    method,
                    rotation_space,
                };
                let handles = self.handles;
                let edges = &mut self.edges[index];
                let parents = &mut self.parents;
                let driver = Driver::Chooser(slot::Chooser::compile(
                    rows,
                    config,
                    self.env.clips,
                    &mut self.layout,
                    |name| link_edge(handles, edges, parents, &node_id, name),
                    &mut inputs,
                )?);
                self.branches.push(Branch { inputs, driver });
                Op::Branch(self.branches.len() - 1)
            }
            ProxyPlayer {
                key,
                fallback,
                options,
                frequency,
                blend_s,
                curve,
                method,
                rotation_space,
            } => {
                ensure!(
                    !key.trim().is_empty()
                        && !options.is_empty()
                        && blend_s.is_finite()
                        && blend_s >= 0.,
                    "invalid proxy_player {node_id}"
                );
                let mut inputs = vec![self.link_child(index, &node_id, &fallback)?];
                let mut handles = BTreeMap::new();
                for (opt_key, input) in options {
                    ensure!(!opt_key.trim().is_empty(), "empty proxy option");
                    handles.insert(opt_key, inputs.len());
                    inputs.push(self.link_child(index, &node_id, &input)?);
                }
                let driver = Driver::Proxy(slot::ProxyPlayer {
                    key,
                    options: handles,
                    frequency,
                    blend_s,
                    curve,
                    method,
                    rotation_space,
                });
                self.branches.push(Branch { inputs, driver });
                Op::Branch(self.branches.len() - 1)
            }
            PoseHistory {
                input,
                pose_count,
                sampling_interval_s,
                collected_bones,
                collected_curves,
                root_bone_recovery_time_s,
            } => {
                ensure!(
                    (2..=128).contains(&pose_count)
                        && sampling_interval_s.is_finite()
                        && sampling_interval_s >= 0.
                        && root_bone_recovery_time_s.is_finite()
                        && root_bone_recovery_time_s >= 0.,
                    "invalid pose_history configuration on {node_id}"
                );
                let label_binding = self.env.label_binding();
                let mut bone_indices = Vec::with_capacity(collected_bones.len());
                for b in &collected_bones {
                    let i = crate::abstract_skeleton::resolve_bone_or_label(
                        label_binding,
                        b,
                        self.env.bones,
                    )
                    .with_context(|| {
                        format!("unknown bone or label '{b}' in pose_history {node_id}")
                    })?;
                    bone_indices.push(i);
                }
                let mut curve_channels = Vec::with_capacity(collected_curves.len());
                for cname in &collected_curves {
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
                        pose_count,
                        sampling_interval_s,
                        collected_bones: bone_indices,
                        collected_curves,
                        root_bone_recovery_time_s,
                    },
                    curve_channels,
                });
                Op::PoseHistory(self.link_child(index, &node_id, &input)?, idx)
            }
            InteractionAlign {
                input,
                blend_duration_s,
                curve,
                warp_translation,
                warp_rotation,
                max_translation_speed,
                max_rotation_speed_rad,
            } => {
                ensure!(
                    blend_duration_s.is_finite()
                        && blend_duration_s >= 0.
                        && max_translation_speed.is_finite()
                        && max_translation_speed >= 0.
                        && max_rotation_speed_rad.is_finite()
                        && max_rotation_speed_rad >= 0.,
                    "invalid interaction_align settings on {node_id}"
                );
                let idx = self.align_nodes.len();
                self.align_nodes.push(InteractionAlignNode {
                    blend_duration_s,
                    curve,
                    warp_translation,
                    warp_rotation,
                    max_translation_speed,
                    max_rotation_speed_rad,
                });
                Op::InteractionAlign(self.link_child(index, &node_id, &input)?, idx)
            }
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
            } => {
                let (clip_id, (range, _)) = self
                    .env
                    .clips
                    .iter()
                    .enumerate()
                    .find(|(_, (r, name))| *name == clip && !r.is_empty())
                    .with_context(|| format!("{node_id} references unknown clip {clip}"))?;
                let clock = self.sequences.len();
                self.sequences.push(timeline::Sequence {
                    node: index,
                    start: range.start,
                    len: range.len(),
                    looping: loop_mode
                        .resolve(self.env.cycles.get(clip_id).is_some_and(Option::is_some)),
                    rate,
                    timeline,
                    tracks: values::Track::compile(tracks, &self.schema)?,
                    knots: Vec::new(),
                });
                Op::Sequence(clock)
            }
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
            } => {
                ensure!(
                    !site.trim().is_empty()
                        && blend_in_s.is_finite()
                        && blend_in_s >= 0.0
                        && blend_out_s.is_finite()
                        && blend_out_s >= 0.0,
                    "invalid injection_site '{site}' on {node_id}"
                );
                ensure!(
                    self.injection_sites.iter().all(|s| s.site.as_ref() != site),
                    "duplicate injection_site '{site}'"
                );
                let resolved_mask = self
                    .resolve_mask(mask.as_deref())?
                    .unwrap_or(Mask::FullBody);
                let idx = self.injection_sites.len();
                self.injection_sites.push(super::injection::SiteNode {
                    site: Arc::from(site),
                    node: index,
                    mask: resolved_mask,
                    additive,
                    default_blend_in_s: blend_in_s,
                    default_blend_out_s: blend_out_s,
                });
                Op::InjectionSite(self.link_child(index, &node_id, &input)?, idx)
            }
            StateMachine {
                entry,
                states,
                transitions,
            }
            | StateTree {
                entry,
                states,
                transitions,
            } => {
                let handles = self.handles;
                let edges = &mut self.edges[index];
                let parents = &mut self.parents;
                self.branches.push(
                    machine::Machine::compile(
                        &node_id,
                        &entry,
                        states,
                        transitions,
                        &mut self.layout,
                        self.env.registry,
                        |name| link_edge(handles, edges, parents, &node_id, name),
                    )
                    .with_context(|| format!("state machine {node_id}"))?,
                );
                Op::Branch(self.branches.len() - 1)
            }
            TraitNode { inputs } => {
                ensure!(!node.traits.is_empty(), "empty trait node on {node_id}");
                let inputs = inputs
                    .iter()
                    .map(|name| self.link_child(index, &node_id, name))
                    .collect::<Result<Vec<_>>>()?;
                for b in &self.bindings[trait_start..] {
                    if let registry::Handler::General(extension) = &b.implementation {
                        extension
                            .validate(inputs.len())
                            .with_context(|| format!("inputs of {node_id}"))?;
                    }
                }
                self.branches.push(Branch {
                    inputs,
                    driver: Driver::Traits,
                });
                Op::Branch(self.branches.len() - 1)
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
            } => {
                let base = self.link_child(index, &node_id, &a)?;
                let input = if a == b && !additive {
                    base
                } else {
                    self.link_child(index, &node_id, &b)?
                };
                let item =
                    self.compile_layer(&node_id, input, weight, mask, additive, rotation_space)?;
                if base == input && !additive {
                    Op::Decorate(base)
                } else {
                    self.layers.push(item);
                    Op::Blend {
                        dynamic: None,
                        base,
                        start: self.layers.len() - 1,
                        end: self.layers.len(),
                    }
                }
            }
            BlendStack {
                base,
                layers: items,
                actions,
                max_active_layers,
            } => self.compile_blend_stack(
                index,
                &node_id,
                base,
                items,
                actions,
                max_active_layers,
            )?,
        };
        self.nodes.push(Node {
            name: Arc::from(node_id),
            op,
            cache: None,
            decorators: trait_start..self.bindings.len(),
        });
        Ok(())
    }

    fn compile_blend_stack(
        &mut self,
        index: usize,
        node_id: &str,
        base: String,
        items: Vec<super::spec::LayerSpec>,
        actions: BTreeMap<String, dynamic::Spec>,
        max_active_layers: usize,
    ) -> Result<Op> {
        ensure!(
            (!items.is_empty() || !actions.is_empty()) && max_active_layers >= 1,
            "invalid blend stack size or max_active_layers"
        );
        let dynamic = if actions.is_empty() {
            None
        } else {
            let mut compiled = Vec::with_capacity(actions.len());
            for (name, mut spec) in actions {
                let mask = self
                    .resolve_mask(spec.mask.as_deref())?
                    .with_context(|| format!("empty dynamic mask on {name}"))?;
                let graph = EvaluationGraph::compile_graph(
                    serde_json::from_value(std::mem::take(&mut spec.graph))?,
                    self.env,
                    Some(&self.schema),
                )
                .with_context(|| format!("stack {node_id} action {name}"))?;
                compiled.push(dynamic::Action::compile(
                    name,
                    spec,
                    mask,
                    graph,
                    self.env.bones,
                    self.env.abstract_skeleton,
                    self.env.attribute_schema,
                )?);
            }
            let slot = self.stacks.len();
            self.stacks.push(dynamic::Stack {
                node: index,
                max_active_layers,
                actions: compiled,
            });
            Some(slot)
        };
        let start = self.layers.len();
        for l in items {
            let input = self.link_child(index, node_id, &l.input)?;
            let layer = self.compile_layer(
                node_id,
                input,
                l.weight,
                l.mask,
                l.additive,
                l.rotation_space,
            )?;
            self.layers.push(layer);
        }
        Ok(Op::Blend {
            dynamic,
            base: self.link_child(index, node_id, &base)?,
            start,
            end: self.layers.len(),
        })
    }
}
