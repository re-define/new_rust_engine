//! Composite branch and dynamic blend-stack node compilation on `GraphBuilder`.

use super::node::{GraphBuilder, link_edge};
use super::{
    Branch, Definition, Driver, EvaluationGraph, Layer, Mask, Op, dynamic, machine, registry, slot,
    spec::LayerSpec,
};
use crate::program::{BlendCurve, BlendMethod};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

impl<'a> GraphBuilder<'a> {
    pub(super) fn compile_branch_node(
        &mut self,
        index: usize,
        node_id: &str,
        trait_start: usize,
        op: Definition,
    ) -> Result<Op> {
        match op {
            Definition::Slot { fallback, options } => {
                self.compile_slot(index, node_id, fallback, options)
            }
            Definition::Chooser {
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
                node_id,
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
            ),
            Definition::ProxyPlayer {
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
                node_id,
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
            ),
            Definition::StateMachine {
                entry,
                states,
                transitions,
            }
            | Definition::StateTree {
                entry,
                states,
                transitions,
            } => self.compile_state_machine(index, node_id, entry, states, transitions),
            Definition::TraitNode { inputs } => {
                self.compile_trait_node(index, node_id, trait_start, inputs)
            }
            Definition::BlendStack {
                base,
                layers: items,
                actions,
                max_active_layers,
            } => self.compile_blend_stack(index, node_id, base, items, actions, max_active_layers),
            _ => unreachable!("compile_branch_node only handles composite branch/stack ops"),
        }
    }

    fn compile_slot(
        &mut self,
        index: usize,
        node_id: &str,
        fallback: String,
        options: BTreeMap<String, String>,
    ) -> Result<Op> {
        ensure!(!options.is_empty(), "empty graph slot {node_id}");
        let mut inputs = vec![self.link_child(index, node_id, &fallback)?];
        let mut handles = BTreeMap::new();
        for (key, input) in options {
            ensure!(!key.trim().is_empty(), "empty slot option");
            handles.insert(key, inputs.len());
            inputs.push(self.link_child(index, node_id, &input)?);
        }
        let driver = Driver::Slot(slot::Slot {
            request: self.slots,
            options: handles,
        });
        self.slots += 1;
        self.branches.push(Branch { inputs, driver });
        Ok(Op::Branch(self.branches.len() - 1))
    }

    fn compile_chooser(
        &mut self,
        index: usize,
        node_id: &str,
        fallback: String,
        rows: Vec<slot::Row>,
        config: slot::ChooserConfig,
    ) -> Result<Op> {
        let mut inputs = vec![self.link_child(index, node_id, &fallback)?];
        let handles = self.handles;
        let edges = &mut self.edges[index];
        let parents = &mut self.parents;
        let driver = Driver::Chooser(slot::Chooser::compile(
            rows,
            config,
            self.env.clips,
            &mut self.layout,
            |name| link_edge(handles, edges, parents, node_id, name),
            &mut inputs,
        )?);
        self.branches.push(Branch { inputs, driver });
        Ok(Op::Branch(self.branches.len() - 1))
    }

    fn compile_proxy_player(
        &mut self,
        index: usize,
        node_id: &str,
        spec: ProxyPlayerInputs,
    ) -> Result<Op> {
        ensure!(
            !spec.key.trim().is_empty()
                && !spec.options.is_empty()
                && spec.blend_s.is_finite()
                && spec.blend_s >= 0.,
            "invalid proxy_player {node_id}"
        );
        let mut inputs = vec![self.link_child(index, node_id, &spec.fallback)?];
        let mut handles = BTreeMap::new();
        for (opt_key, input) in spec.options {
            ensure!(!opt_key.trim().is_empty(), "empty proxy option");
            handles.insert(opt_key, inputs.len());
            inputs.push(self.link_child(index, node_id, &input)?);
        }
        let driver = Driver::Proxy(slot::ProxyPlayer {
            key: spec.key,
            options: handles,
            frequency: spec.frequency,
            blend_s: spec.blend_s,
            curve: spec.curve,
            method: spec.method,
            rotation_space: spec.rotation_space,
        });
        self.branches.push(Branch { inputs, driver });
        Ok(Op::Branch(self.branches.len() - 1))
    }

    fn compile_state_machine(
        &mut self,
        index: usize,
        node_id: &str,
        entry: String,
        states: Vec<machine::StateSpec>,
        transitions: Vec<machine::EdgeSpec>,
    ) -> Result<Op> {
        let handles = self.handles;
        let edges = &mut self.edges[index];
        let parents = &mut self.parents;
        self.branches.push(
            machine::Machine::compile(
                node_id,
                &entry,
                states,
                transitions,
                &mut self.layout,
                self.env.registry,
                |name| link_edge(handles, edges, parents, node_id, name),
            )
            .with_context(|| format!("state machine {node_id}"))?,
        );
        Ok(Op::Branch(self.branches.len() - 1))
    }

    fn compile_trait_node(
        &mut self,
        index: usize,
        node_id: &str,
        trait_start: usize,
        input_names: Vec<String>,
    ) -> Result<Op> {
        ensure!(
            self.bindings.len() > trait_start,
            "empty trait node on {node_id}"
        );
        let inputs = input_names
            .iter()
            .map(|name| self.link_child(index, node_id, name))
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
        Ok(Op::Branch(self.branches.len() - 1))
    }

    fn compile_blend_stack(
        &mut self,
        index: usize,
        node_id: &str,
        base: String,
        items: Vec<LayerSpec>,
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
                let mask: Mask = self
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
            let layer: Layer = self.compile_layer(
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

struct ProxyPlayerInputs {
    key: String,
    fallback: String,
    options: BTreeMap<String, String>,
    frequency: slot::EvaluationFrequency,
    blend_s: f32,
    curve: BlendCurve,
    method: BlendMethod,
    rotation_space: crate::BlendRotationSpace,
}
