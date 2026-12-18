mod link;
use super::*;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    root: String,
    #[serde(default)]
    subgraphs: BTreeMap<String, link::Template>,
    nodes: Vec<NamedNode>,
    #[serde(default)]
    channels: BTreeMap<String, values::Spec>,
    #[serde(default)]
    mover_actions: BTreeMap<String, mover::Spec>,
    #[serde(default)]
    masks: BTreeMap<String, MaskSpec>,
    #[serde(default)]
    parameters: BTreeMap<String, Parameter>,
    #[serde(default)]
    history: Option<PoseStage>,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct MaskSpec {
    default: f32,
    hip: f32,
    bones: BTreeMap<String, f32>,
}
#[derive(Deserialize)]
struct NamedNode {
    id: String,
    #[serde(default)]
    traits: Vec<registry::Spec>,
    #[serde(flatten)]
    op: Definition,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerSpec {
    input: String,
    weight: WeightSpec,
    mask: Option<String>,
    #[serde(default)]
    additive: bool,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Definition {
    #[serde(skip)]
    Alias {
        input: String,
    },
    Operation {
        name: String,
        inputs: Vec<String>,
        #[serde(default)]
        params: serde_json::Value,
    },
    GraphInput {
        name: String,
    },
    Subgraph {
        graph: String,
        #[serde(default)]
        inputs: BTreeMap<String, String>,
    },
    Slot {
        fallback: String,
        options: BTreeMap<String, String>,
    },
    Chooser {
        fallback: String,
        rows: Vec<slot::Row>,
        #[serde(default)]
        blend_s: f32,
        #[serde(default)]
        curve: BlendCurve,
    },
    Mover {
        input: String,
    },
    MotionMatch {
        footsteps: Option<[Arc<str>; 2]>,
    },
    Previous,
    Reference,
    Sequence {
        clip: String,
        #[serde(default)]
        loop_mode: timeline::LoopMode,
        #[serde(default = "unit_rate")]
        rate: f32,
        #[serde(default)]
        timeline: timeline::Timeline,
        #[serde(default)]
        tracks: values::Tracks,
    },
    Inertialize {
        input: String,
    },
    FootIk {
        input: String,
    },
    UpperBody {
        input: String,
    },
    Traversal {
        input: String,
    },
    DoubleJump {
        input: String,
    },
    Hit {
        input: String,
    },
    StateMachine {
        entry: String,
        states: Vec<machine::StateSpec>,
        #[serde(default)]
        transitions: Vec<machine::EdgeSpec>,
    },
    TraitNode {
        inputs: Vec<String>,
    },
    TraitStack {
        input: String,
    },
    Blend {
        a: String,
        b: String,
        weight: WeightSpec,
        mask: Option<String>,
        #[serde(default)]
        additive: bool,
    },
    BlendStack {
        base: String,
        #[serde(default)]
        layers: Vec<LayerSpec>,
        #[serde(default)]
        actions: BTreeMap<String, dynamic::Spec>,
    },
}
fn unit_rate() -> f32 {
    1.
}

impl EvaluationGraph {
    pub(crate) fn compile(
        json: &[u8],
        clips: &[(Range<usize>, String)],
        cycles: &[Option<glam::Vec2>],
        bones: &[String],
        registry: &TraitRegistry,
    ) -> Result<Self> {
        Self::compile_graph(
            serde_json::from_slice(json)?,
            clips,
            cycles,
            bones,
            registry,
            None,
        )
    }

    fn compile_graph(
        mut description: Description,
        clips: &[(Range<usize>, String)],
        cycles: &[Option<glam::Vec2>],
        bones: &[String],
        registry: &TraitRegistry,
        inherited: Option<&Arc<values::Schema>>,
    ) -> Result<Self> {
        link::expand(&mut description.nodes, &description.subgraphs)?;
        static NEXT_GRAPH: AtomicU64 = AtomicU64::new(1);
        let graph_id = NEXT_GRAPH.fetch_add(1, Ordering::Relaxed);
        let schema = if let Some(parent) = inherited {
            ensure!(
                description.channels.is_empty(),
                "owned graphs inherit channels from their parent"
            );
            parent.clone()
        } else {
            values::Schema::compile(graph_id, description.channels, bones)?
        };
        let n = description.nodes.len();
        ensure!(n > 0, "empty pose graph");
        let mut handles = HashMap::with_capacity(n);
        for (i, node) in description.nodes.iter().enumerate() {
            ensure!(
                !node.id.trim().is_empty() && handles.insert(node.id.clone(), i).is_none(),
                "empty or duplicate pose node '{}'",
                node.id
            );
        }
        let root = *handles
            .get(&description.root)
            .context("unknown pose graph root")?;
        let mut masks = Vec::new();
        let mut mask_ids = HashMap::new();
        let unit = |v: &f32| (0.0..=1.0).contains(v);
        for (name, spec) in description.masks {
            ensure!(
                !name.trim().is_empty() && name != "full_body" && name != "upper_body",
                "invalid or reserved mask '{name}'"
            );
            ensure!(
                unit(&spec.default) && unit(&spec.hip) && spec.bones.values().all(unit),
                "invalid mask weight in {name}"
            );
            let mut weights = vec![spec.default; bones.len()];
            for (bone, w) in spec.bones {
                let i = bones
                    .iter()
                    .position(|b| *b == bone)
                    .with_context(|| format!("unknown bone {bone} in {name}"))?;
                weights[i] = w;
            }
            // Fold the two endpoints only. An all-zero mask must not
            // start a clock, take leadership, or generate hidden events.
            let mask = if spec.hip == 0. && weights.iter().all(|&w| w == 0.) {
                None
            } else if spec.hip == 1. && weights.iter().all(|&w| w == 1.) {
                Some(Mask::FullBody)
            } else {
                let id = masks.len();
                masks.push(CompiledMask {
                    hip: spec.hip,
                    weights,
                });
                Some(Mask::Named(id))
            };
            mask_ids.insert(name, mask);
        }
        let resolve_mask = |mask: Option<&str>| -> Result<Option<Mask>> {
            Ok(match mask {
                None | Some("full_body") => Some(Mask::FullBody),
                Some("upper_body") => Some(Mask::UpperBody),
                Some(m) => *mask_ids
                    .get(m)
                    .with_context(|| format!("unknown pose mask {m}"))?,
            })
        };
        let mut nodes = Vec::with_capacity(n);
        let mut edges = vec![Vec::new(); n];
        let mut parents = vec![0usize; n];
        let mut layers = Vec::new();
        let mut stacks = Vec::new();
        let mut sequences = Vec::new();
        let mut layout = parameters::Layout::compile(description.parameters)?;
        for node in &description.nodes {
            if matches!(node.op, Definition::Sequence { .. }) {
                layout.add_sequence(&node.id);
            }
        }
        let mut operations = Vec::new();
        let mut branches = Vec::new();
        let mut bindings = Vec::new();
        let mut state_size = 0;
        let mut matching = Vec::new();
        let mut feet = None;
        let mut slots = 0;
        let mut has_inertialization = false;
        let mut footsteps = None;
        for (index, node) in description.nodes.into_iter().enumerate() {
            let mut child = |name: &str| -> Result<usize> {
                let id = *handles
                    .get(name)
                    .with_context(|| format!("{} references missing input {name}", node.id))?;
                edges[index].push(id);
                parents[id] += 1;
                Ok(id)
            };
            let trait_start = bindings.len();
            for spec in &node.traits {
                bindings.push(
                    registry
                        .bind(index, trait_start, spec, bones, &mut state_size)
                        .with_context(|| format!("node {}", node.id))?,
                );
            }
            let layer = |input: usize,
                         weight: WeightSpec,
                         mask: Option<String>,
                         additive: bool|
             -> Result<Layer> {
                let weight = match weight {
                    WeightSpec::Fixed(w) => Weight::Fixed(w),
                    WeightSpec::Bound(s) => Weight::Bound(s),
                    WeightSpec::Pin { parameter } => {
                        Weight::Pin(layout.parameter(&parameter, Parameter::Float(0.))?)
                    }
                };
                if let Weight::Fixed(w) = weight {
                    ensure!(unit(&w), "invalid blend weight for {}", node.id);
                }
                let mask = resolve_mask(mask.as_deref())?;
                Ok(Layer {
                    input,
                    additive,
                    weight: if mask.is_none() {
                        Weight::Fixed(0.)
                    } else {
                        weight
                    },
                    mask: mask.unwrap_or(Mask::FullBody),
                })
            };
            use Definition::*;
            let op = match node.op {
                Operation {
                    name,
                    inputs,
                    params,
                } => {
                    let inputs = inputs
                        .iter()
                        .map(|input| child(input))
                        .collect::<Result<Vec<_>>>()?;
                    operations.push(
                        registry
                            .operations
                            .compile(&name, params, inputs, bones, &schema)
                            .with_context(|| format!("operation on {}", node.id))?,
                    );
                    Op::Operation(operations.len() - 1)
                }
                Alias { input } => Op::Decorate(child(&input)?),
                GraphInput { .. } | Subgraph { .. } => {
                    anyhow::bail!("unresolved graph input on {}", node.id)
                }
                Slot { fallback, options } => {
                    ensure!(!options.is_empty(), "empty graph slot {}", node.id);
                    let mut inputs = vec![child(&fallback)?];
                    let mut handles = BTreeMap::new();
                    for (key, input) in options {
                        ensure!(!key.trim().is_empty(), "empty slot option");
                        handles.insert(key, inputs.len());
                        inputs.push(child(&input)?);
                    }
                    let driver = Driver::Slot(slot::Slot {
                        request: slots,
                        options: handles,
                    });
                    slots += 1;
                    branches.push(Branch { inputs, driver });
                    Op::Branch(branches.len() - 1)
                }
                Chooser {
                    fallback,
                    rows,
                    blend_s,
                    curve,
                } => {
                    let mut inputs = vec![child(&fallback)?];
                    let driver = Driver::Chooser(slot::Chooser::compile(
                        rows,
                        blend_s,
                        curve,
                        &mut layout,
                        child,
                        &mut inputs,
                    )?);
                    branches.push(Branch { inputs, driver });
                    Op::Branch(branches.len() - 1)
                }
                Mover { input } => Op::Mover(child(&input)?),
                MotionMatch { footsteps: events } => {
                    matching.push(index);
                    if let Some(events) = events {
                        ensure!(
                            footsteps.is_none() && events.iter().all(|e| !e.trim().is_empty()),
                            "invalid or duplicate footstep source"
                        );
                        footsteps = Some((index, events));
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
                    let (clip_id, (range, _)) = clips
                        .iter()
                        .enumerate()
                        .find(|(_, (r, name))| *name == clip && !r.is_empty())
                        .with_context(|| format!("{} references unknown clip {clip}", node.id))?;
                    let clock = sequences.len();
                    sequences.push(timeline::Sequence {
                        node: index,
                        start: range.start,
                        len: range.len(),
                        looping: loop_mode
                            .resolve(cycles.get(clip_id).is_some_and(Option::is_some)),
                        rate,
                        timeline,
                        tracks: values::Track::compile(tracks, &schema)?,
                        knots: Vec::new(),
                    });
                    Op::Sequence(clock)
                }
                Inertialize { input } => {
                    has_inertialization = true;
                    Op::Modify(child(&input)?, Modifier::Inertialize)
                }
                FootIk { input } => {
                    ensure!(feet.is_none(), "use one shared foot_ik node per actor");
                    feet = Some(index);
                    Op::Modify(child(&input)?, Modifier::FootIk)
                }
                UpperBody { input } => Op::Modify(child(&input)?, Modifier::UpperBody),
                Traversal { input } => Op::Traversal(child(&input)?),
                DoubleJump { input } => Op::Modify(child(&input)?, Modifier::DoubleJump),
                Hit { input } => Op::Modify(child(&input)?, Modifier::Hit),
                StateMachine {
                    entry,
                    states,
                    transitions,
                } => {
                    branches.push(
                        machine::Machine::compile(
                            &node.id,
                            &entry,
                            states,
                            transitions,
                            &mut layout,
                            child,
                        )
                        .with_context(|| format!("state machine {}", node.id))?,
                    );
                    Op::Branch(branches.len() - 1)
                }
                TraitNode { inputs } => {
                    ensure!(!node.traits.is_empty(), "empty trait node on {}", node.id);
                    let inputs = inputs
                        .iter()
                        .map(|name| child(name))
                        .collect::<Result<Vec<_>>>()?;
                    for b in &bindings[trait_start..] {
                        if let registry::Handler::General(extension) = &b.implementation {
                            extension
                                .validate(inputs.len())
                                .with_context(|| format!("inputs of {}", node.id))?;
                        }
                    }
                    branches.push(Branch {
                        inputs,
                        driver: Driver::Traits,
                    });
                    Op::Branch(branches.len() - 1)
                }
                TraitStack { input } => {
                    ensure!(!node.traits.is_empty(), "empty trait stack on {}", node.id);
                    Op::Decorate(child(&input)?)
                }
                Blend {
                    a,
                    b,
                    weight,
                    mask,
                    additive,
                } => {
                    let base = child(&a)?;
                    let input = if a == b && !additive {
                        base
                    } else {
                        child(&b)?
                    };
                    let item = layer(input, weight, mask, additive)?;
                    if base == input && !additive {
                        Op::Decorate(base)
                    } else {
                        layers.push(item);
                        Op::Blend {
                            dynamic: None,
                            base,
                            start: layers.len() - 1,
                            end: layers.len(),
                        }
                    }
                }
                BlendStack {
                    base,
                    layers: items,
                    actions,
                } => {
                    ensure!(
                        !items.is_empty() || !actions.is_empty(),
                        "invalid blend stack size"
                    );
                    let dynamic = if actions.is_empty() {
                        None
                    } else {
                        let mut compiled = Vec::with_capacity(actions.len());
                        for (name, mut spec) in actions {
                            let mask = resolve_mask(spec.mask.as_deref())?
                                .with_context(|| format!("empty dynamic mask on {name}"))?;
                            let graph = Self::compile_graph(
                                serde_json::from_value(std::mem::take(&mut spec.graph))?,
                                clips,
                                cycles,
                                bones,
                                registry,
                                Some(&schema),
                            )
                            .with_context(|| format!("stack {} action {name}", node.id))?;
                            compiled
                                .push(dynamic::Action::compile(name, spec, mask, graph, bones)?);
                        }
                        let slot = stacks.len();
                        stacks.push(dynamic::Stack {
                            node: index,
                            actions: compiled,
                        });
                        Some(slot)
                    };
                    let start = layers.len();
                    for l in items {
                        layers.push(layer(child(&l.input)?, l.weight, l.mask, l.additive)?);
                    }
                    Op::Blend {
                        dynamic,
                        base: child(&base)?,
                        start,
                        end: layers.len(),
                    }
                }
            };
            nodes.push(Node {
                name: Arc::from(node.id),
                op,
                cache: None,
                decorators: trait_start..bindings.len(),
            });
        }
        // Explicit DFS frames avoid stack overflow on deep valid pipelines.
        let mut order = Vec::with_capacity(n);
        let mut state = vec![0; n];
        let mut pending = vec![(root, 0)];
        state[root] = 1;
        while let Some((i, next)) = pending.last_mut() {
            if let Some(&child) = edges[*i].get(*next) {
                *next += 1;
                ensure!(state[child] != 1, "pose cycle at {}", nodes[child].name);
                if state[child] == 0 {
                    state[child] = 1;
                    pending.push((child, 0));
                }
            } else {
                state[*i] = 2;
                order.push(*i);
                pending.pop();
            }
        }
        order.reverse();
        let mut next_cache = 0;
        for (i, node) in nodes.iter_mut().enumerate() {
            ensure!(state[i] == 2, "unreachable pose node {}", node.name);
            if parents[i] > 1 {
                node.cache = Some(next_cache);
                next_cache += 1;
            }
        }
        let groups = timeline::compile(&mut sequences)?;
        // A stage explicitly authored by the graph is itself a request to
        // expose every joint. Otherwise combine the declared readers once.
        let history_minimum = if description.history.is_some() {
            crate::HistoryScope::Full
        } else {
            bindings
                .iter()
                .map(|b| match &b.implementation {
                    registry::Handler::General(t) => t.history_scope(),
                    registry::Handler::Pose(t) => t.history_scope(),
                })
                .chain(
                    operations
                        .iter()
                        .map(|op| op.implementation.history_scope()),
                )
                .max()
                .unwrap_or_default()
        };
        Ok(Self {
            id: graph_id,
            schema,
            operations,
            nodes,
            root,
            order,
            layers,
            stacks,
            masks,
            sequences,
            groups,
            layout,
            actions: mover::Actions::compile(description.mover_actions, clips)?,
            branches,
            bindings: bindings.into(),
            state_size,
            matching,
            slots,
            feet,
            has_inertialization,
            footsteps,
            history: description.history.unwrap_or_default(),
            history_minimum,
        })
    }
}
