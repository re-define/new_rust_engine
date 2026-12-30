//! Per-node compilation pass lowering `spec::NamedNode` entries into graph tables.

use super::{
    Branch, Definition, GraphCompileEnv, InteractionAlignNode, Layer, Mask, Modifier, NamedNode,
    Node, Op, Parameter, PoseHistoryNode, Weight, WeightSpec, dynamic, is_unit_weight, operation,
    parameters, registry, timeline, values,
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
            op @ (Slot { .. }
            | Chooser { .. }
            | ProxyPlayer { .. }
            | StateMachine { .. }
            | StateTree { .. }
            | TraitNode { .. }
            | BlendStack { .. }) => self.compile_branch_node(index, &node_id, trait_start, op)?,
            op @ (Operation { .. }
            | PoseHistory { .. }
            | InteractionAlign { .. }
            | Sequence { .. }
            | InjectionSite { .. }
            | Blend { .. }) => self.compile_pose_node(index, &node_id, op)?,
            Alias { input } => Op::Decorate(self.link_child(index, &node_id, &input)?),
            GraphInput { .. } | Subgraph { .. } => {
                anyhow::bail!("unresolved graph input on {node_id}")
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
            TraitStack { input } => {
                ensure!(!node.traits.is_empty(), "empty trait stack on {node_id}");
                Op::Decorate(self.link_child(index, &node_id, &input)?)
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
}
