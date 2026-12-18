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
    nodes: Vec<NamedNode>,
    #[serde(default)]
    masks: BTreeMap<String, MaskSpec>,
    #[serde(default)]
    parameters: BTreeMap<String, Parameter>,
    #[serde(default)]
    history: PoseStage,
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
    weight: Weight,
    mask: Option<String>,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Definition {
    MotionMatch {
        footsteps: Option<[Arc<str>; 2]>,
    },
    Previous,
    Reference,
    Sequence {
        clip: String,
        #[serde(default = "unit_rate")]
        rate: f32,
        #[serde(default)]
        timeline: timeline::Timeline,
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
        weight: Weight,
        mask: Option<String>,
    },
    BlendStack {
        base: String,
        layers: Vec<LayerSpec>,
    },
}
fn unit_rate() -> f32 {
    1.
}

impl EvaluationGraph {
    pub(crate) fn compile(
        json: &[u8],
        clips: &[(Range<usize>, String)],
        bones: &[String],
        registry: &TraitRegistry,
    ) -> Result<Self> {
        let description: Description = serde_json::from_slice(json)?;
        let n = description.nodes.len();
        ensure!(
            (1..=MAX_NODES).contains(&n),
            "pose graph needs 1..={MAX_NODES} nodes"
        );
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
        let mut nodes = Vec::with_capacity(n);
        let mut edges = vec![Vec::new(); n];
        let mut parents = vec![0usize; n];
        let mut layers = Vec::new();
        let mut sequences = Vec::new();
        let mut layout = parameters::Layout::compile(description.parameters)?;
        let mut branches = Vec::new();
        let mut bindings = Vec::new();
        let mut state_size = 0;
        let mut matching = 0u64;
        let mut feet = 0u64;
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
            let layer = |input: usize, weight: Weight, mask: Option<String>| -> Result<Layer> {
                if let Weight::Fixed(w) = weight {
                    ensure!(unit(&w), "invalid blend weight for {}", node.id);
                }
                let mask = match mask.as_deref() {
                    None | Some("full_body") => Some(Mask::FullBody),
                    Some("upper_body") => Some(Mask::UpperBody),
                    Some(m) => *mask_ids
                        .get(m)
                        .with_context(|| format!("unknown pose mask {m}"))?,
                };
                Ok(Layer {
                    input,
                    weight: if mask.is_none() {
                        Weight::Fixed(0.)
                    } else {
                        weight
                    },
                    mask: mask.unwrap_or(Mask::FullBody),
                })
            };
            let bit = 1u64 << index;
            use Definition::*;
            let op = match node.op {
                MotionMatch { footsteps: events } => {
                    matching |= bit;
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
                    rate,
                    timeline,
                } => {
                    let (range, _) = clips
                        .iter()
                        .find(|(r, name)| *name == clip && !r.is_empty())
                        .with_context(|| format!("{} references unknown clip {clip}", node.id))?;
                    let clock = sequences.len();
                    sequences.push(timeline::Sequence {
                        node: index,
                        start: range.start,
                        len: range.len(),
                        rate,
                        timeline,
                        knots: Vec::new(),
                    });
                    Op::Sequence(clock)
                }
                Inertialize { input } => {
                    has_inertialization = true;
                    Op::Modify(child(&input)?, Modifier::Inertialize)
                }
                FootIk { input } => {
                    ensure!(feet == 0, "use one shared foot_ik node per actor");
                    feet = bit;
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
                Blend { a, b, weight, mask } => {
                    let base = child(&a)?;
                    let input = if a == b { base } else { child(&b)? };
                    let item = layer(input, weight, mask)?;
                    if base == input {
                        Op::Decorate(base)
                    } else {
                        layers.push(item);
                        Op::Blend {
                            base,
                            start: layers.len() - 1,
                            end: layers.len(),
                        }
                    }
                }
                BlendStack {
                    base,
                    layers: items,
                } => {
                    ensure!(
                        (1..=MAX_NODES).contains(&items.len()),
                        "invalid blend stack size"
                    );
                    let start = layers.len();
                    for l in items {
                        layers.push(layer(child(&l.input)?, l.weight, l.mask)?);
                    }
                    Op::Blend {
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
        fn visit(
            i: usize,
            nodes: &[Node],
            edges: &[Vec<usize>],
            state: &mut [u8],
            order: &mut Vec<usize>,
        ) -> Result<()> {
            ensure!(state[i] != 1, "pose cycle at {}", nodes[i].name);
            if state[i] == 0 {
                state[i] = 1;
                for &next in &edges[i] {
                    visit(next, nodes, edges, state, order)?;
                }
                order.push(i);
                state[i] = 2;
            }
            Ok(())
        }
        let mut state = vec![0; n];
        let mut order = Vec::with_capacity(n);
        visit(root, &nodes, &edges, &mut state, &mut order)?;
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
        static NEXT_GRAPH: AtomicU64 = AtomicU64::new(1);
        Ok(Self {
            id: NEXT_GRAPH.fetch_add(1, Ordering::Relaxed),
            nodes,
            root,
            order,
            layers,
            masks,
            sequences,
            groups,
            layout,
            branches,
            bindings: bindings.into(),
            state_size,
            matching,
            feet,
            has_inertialization,
            footsteps,
            history: description.history,
        })
    }
}
