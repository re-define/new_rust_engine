//! A bounded expression graph with a common CPU/GPU instruction stream.
//! Instances supply the inputs. Only reachable instructions enter the program.
//! Output registers are one-based. Zero means retain the corresponding input.
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use std::sync::Arc;

pub type Value = [f32; 4];
pub type NodeId = usize;
pub const MAX_REGISTERS: usize = 16;
const MAX_NODES: usize = 128;

/// Coefficients independent of sunlight, camera exposure and wetness.
/// Thickness is in metres and absorption is the extinction per metre.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpticalLayers {
    pub clearcoat: f32,
    pub coat_roughness: f32,
    pub anisotropy: f32,
    pub ior: f32,
    pub transmission: f32,
    pub thickness: f32,
    pub subsurface: f32,
    pub thin: bool,
    pub absorption: [f32; 3],
}
impl Default for OpticalLayers {
    fn default() -> Self {
        Self {
            clearcoat: 0.,
            coat_roughness: 0.16,
            anisotropy: 0.,
            ior: 1.5,
            transmission: 0.,
            thickness: 0.005,
            subsurface: 0.,
            thin: false,
            absorption: [0.; 3],
        }
    }
}
impl OpticalLayers {
    pub fn validate(self) -> Result<()> {
        ensure!(
            [
                self.clearcoat,
                self.coat_roughness,
                self.transmission,
                self.subsurface
            ]
            .iter()
            .all(|x| (0.0..=1.0).contains(x))
                && (-1.0..=1.0).contains(&self.anisotropy)
                && (1.0..=3.0).contains(&self.ior)
                && self
                    .absorption
                    .into_iter()
                    .chain([self.thickness])
                    .all(|v| v.is_finite() && v >= 0.),
            "invalid optical layer coefficients"
        );
        Ok(())
    }
    pub fn reflectance(self) -> f32 {
        ((self.ior - 1.) / (self.ior + 1.)).powi(2)
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum Input {
    Base,
    Properties,
    Emission,
    Uv,
    Albedo,
    Orm,
    Detail,
    Parameter,
    Coverage,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    Input(Input),
    Constant(Value),
    Add(NodeId, NodeId),
    Mul(NodeId, NodeId),
    Mix(NodeId, NodeId, NodeId),
    Channel(NodeId, u8),
    Saturate(NodeId),
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaterialGraph {
    pub nodes: Vec<Node>,
    pub color: Option<NodeId>,
    /// Perceptual roughness, metallic, unused, unused.
    pub properties: Option<NodeId>,
    pub emission: Option<NodeId>,
    /// Red channel. Restricted to UV, coverage, parameters and constants so
    /// visibility and bake need no access to the fully shaded material.
    pub opacity: Option<NodeId>,
}

/// Immutable bytecode. Equal programs can be interned across asset names.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct SurfaceProgram {
    words: Vec<[u32; 4]>,
}
impl SurfaceProgram {
    pub fn words(&self) -> &[[u32; 4]] {
        &self.words
    }
    pub fn texture_mask(&self) -> u32 {
        self.words[0][2]
    }
    pub fn visibility_offset(&self) -> u32 {
        self.words[0][3]
    }
    /// Recognize the exact Base × uniform kernel *after* folding and
    /// dead-code removal. The multiplier may itself be a parameter graph.
    /// Every other output, non-uniform operand or non-finite result keeps
    /// the original program. No reassociation across a pixel operation.
    pub fn base_multiplier(&self, parameter: Value) -> Option<Value> {
        let [count, outputs, _, _] = self.words[0];
        if outputs == 0 || outputs > MAX_REGISTERS as u32 {
            return None;
        }
        let mut uniform = [None; MAX_REGISTERS + 1];
        let mut base = 0;
        for i in 1..=count as usize {
            let [op, a, b, c] = self.words[2 * i - 1].map(|x| x as usize);
            let op = op as u32;
            if i == outputs as usize {
                if op != MUL || base == 0 {
                    return None;
                }
                let factor = if a == base {
                    uniform[b]
                } else if b == base {
                    uniform[a]
                } else {
                    None
                };
                return factor.filter(|v: &Value| v.iter().all(|x| x.is_finite()));
            }
            uniform[i] = Some(match op {
                CONSTANT => self.words[2 * i].map(f32::from_bits),
                INPUT => match INPUTS[a] {
                    Input::Base => {
                        base = i;
                        continue;
                    }
                    Input::Parameter => parameter,
                    _ => return None,
                },
                _ => {
                    let y = if matches!(op, MUL | MIX | ADD) {
                        uniform[b]?
                    } else {
                        [0.; 4]
                    };
                    let z = if op == MIX { uniform[c]? } else { [0.; 4] };
                    calculate(op, uniform[a]?, y, z, b as u32)
                }
            });
        }
        None
    }
    /// Raster and ray shaders consume the same program. Offline baking
    /// provides footprint-filtered inputs rather than sampling resident pages.
    pub fn evaluate(&self, visibility: bool, input: impl Fn(Input) -> Value) -> [Option<Value>; 4] {
        let start = if visibility {
            self.visibility_offset() as usize
        } else {
            0
        };
        if visibility && start == 0 {
            return [None; 4];
        }
        let [count, outputs, ..] = self.words[start];
        let mut regs = [[0.; 4]; MAX_REGISTERS + 1];
        for i in 0..count as usize {
            let [op, a, b, c] = self.words[start + 1 + 2 * i];
            let v = match op {
                CONSTANT => self.words[start + 2 + 2 * i].map(f32::from_bits),
                INPUT => input(INPUTS[a as usize]),
                _ => calculate(op, regs[a as usize], regs[b as usize], regs[c as usize], b),
            };
            regs[i + 1] = v;
        }
        outputs
            .to_le_bytes()
            .map(|r| (r != 0).then_some(regs[r as usize]))
    }
}

const INPUTS: [Input; 9] = [
    Input::Base,
    Input::Properties,
    Input::Emission,
    Input::Uv,
    Input::Albedo,
    Input::Orm,
    Input::Detail,
    Input::Parameter,
    Input::Coverage,
];
const CONSTANT: u32 = 0;
const INPUT: u32 = 1;
const ADD: u32 = 2;
const MUL: u32 = 3;
const MIX: u32 = 4;
const CHANNEL: u32 = 5;
const SATURATE: u32 = 6;

fn calculate(op: u32, x: Value, y: Value, z: Value, channel: u32) -> Value {
    std::array::from_fn(|i| match op {
        ADD => x[i] + y[i],
        MUL => x[i] * y[i],
        MIX => x[i] + (y[i] - x[i]) * z[i],
        CHANNEL => x[channel as usize],
        SATURATE => x[i].clamp(0., 1.),
        _ => unreachable!(),
    })
}

#[derive(Clone, Copy)]
enum Expression {
    Literal(Value),
    Input(Input),
    Operation(u32, [NodeId; 3], u8),
}

fn fold(
    nodes: &[Node],
    id: NodeId,
    active: &mut [bool],
    done: &mut [Option<Expression>],
) -> Result<Expression> {
    let Some(&node) = nodes.get(id) else {
        bail!("invalid material node {id}")
    };
    if let Some(v) = done[id] {
        return Ok(v);
    }
    ensure!(!active[id], "material graph cycle at node {id}");
    active[id] = true;
    let mut operation = |op: u32, args: &[usize], channel: u8| -> Result<Expression> {
        ensure!(channel < 4, "invalid component {channel}");
        let mut values = [[0.; 4]; 3];
        let mut refs = [usize::MAX; 3];
        let mut constant = true;
        for (i, &v) in args.iter().enumerate() {
            match fold(nodes, v, active, done)? {
                Expression::Literal(x) => values[i] = x,
                _ => constant = false,
            }
            refs[i] = v;
        }
        Ok(if constant {
            Expression::Literal(calculate(
                op,
                values[0],
                values[1],
                values[2],
                u32::from(channel),
            ))
        } else {
            Expression::Operation(op, refs, channel)
        })
    };
    let expr = match node {
        Node::Constant(x) => Expression::Literal(x),
        Node::Input(i) => Expression::Input(i),
        Node::Add(a, b) => operation(ADD, &[a, b], 0)?,
        Node::Mul(a, b) => operation(MUL, &[a, b], 0)?,
        Node::Mix(a, b, t) => operation(MIX, &[a, b, t], 0)?,
        Node::Channel(a, i) => operation(CHANNEL, &[a], i)?,
        Node::Saturate(a) => operation(SATURATE, &[a], 0)?,
    };
    if let Expression::Literal(x) = expr {
        ensure!(
            x.into_iter().all(f32::is_finite),
            "non-finite material expression {id}"
        );
    }
    active[id] = false;
    done[id] = Some(expr);
    Ok(expr)
}

struct Compiler<'a> {
    expressions: &'a [Option<Expression>],
    slots: Vec<u8>,
    code: Vec<[[u32; 4]; 2]>,
    textures: u32,
    visibility: bool,
}
impl Compiler<'_> {
    fn emit(&mut self, id: usize) -> Result<u8> {
        if self.slots[id] != 0 {
            return Ok(self.slots[id]);
        }
        let mut instruction = [[0; 4]; 2];
        match self.expressions[id].unwrap() {
            Expression::Literal(x) => instruction[1] = x.map(f32::to_bits),
            Expression::Input(i) => {
                ensure!(
                    !self.visibility || matches!(i, Input::Uv | Input::Coverage | Input::Parameter),
                    "opacity uses a shaded input"
                );
                self.textures |= match i {
                    Input::Albedo => 1,
                    Input::Orm => 2,
                    Input::Detail => 4,
                    _ => 0,
                };
                instruction[0] = [INPUT, i as u32, 0, 0];
            }
            Expression::Operation(op, args, channel) => {
                instruction[0][0] = op;
                for (i, a) in args.into_iter().enumerate() {
                    if a != usize::MAX {
                        instruction[0][i + 1] = u32::from(self.emit(a)?);
                    }
                }
                if op == CHANNEL {
                    instruction[0][2] = u32::from(channel);
                }
            }
        }
        let index = if let Some(i) = self.code.iter().position(|x| *x == instruction) {
            i
        } else {
            ensure!(
                self.code.len() < MAX_REGISTERS,
                "material exceeds {MAX_REGISTERS} live instructions"
            );
            self.code.push(instruction);
            self.code.len() - 1
        };
        self.slots[id] = (index + 1) as u8;
        Ok(self.slots[id])
    }
}

impl MaterialGraph {
    pub fn compile(&self) -> Result<Arc<SurfaceProgram>> {
        ensure!(self.nodes.len() <= MAX_NODES, "material graph too large");
        let mut done = vec![None; self.nodes.len()];
        let mut active = vec![false; self.nodes.len()];
        let outputs = [self.color, self.properties, self.emission, self.opacity];
        for id in (0..self.nodes.len()).chain(outputs.into_iter().flatten()) {
            fold(&self.nodes, id, &mut active, &mut done)?;
        }
        let mut words = Vec::new();
        for visibility in [false, true] {
            if visibility && self.opacity.is_none() {
                break;
            }
            let mut c = Compiler {
                expressions: &done,
                slots: vec![0; done.len()],
                code: Vec::new(),
                textures: 0,
                visibility,
            };
            let mut regs = [0; 4];
            for (i, id) in outputs.iter().enumerate() {
                if let Some(id) = id
                    && (!visibility || i == 3)
                {
                    regs[i] = c.emit(*id)?;
                }
            }
            if visibility {
                let offset = words.len() as u32;
                let header: &mut [u32; 4] = &mut words[0];
                header[3] = offset;
            }
            words.push([c.code.len() as u32, u32::from_le_bytes(regs), c.textures, 0]);
            words.extend(c.code.into_iter().flatten());
        }
        Ok(Arc::new(SurfaceProgram { words }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_uniform_color_multipliers_skip_interpretation() -> Result<()> {
        let mut graph = MaterialGraph {
            nodes: vec![
                Node::Input(Input::Base),
                Node::Input(Input::Parameter),
                Node::Constant([0.5; 4]),
                Node::Mul(1, 2),
                Node::Mul(3, 0),
            ],
            color: Some(4),
            ..Default::default()
        };
        let p = graph.compile()?;
        for param in [[1.; 4], [2., 0.25, 0.5, 0.]] {
            let k = p.base_multiplier(param).unwrap();
            let base = [0.6, 0.7, 0.3, 1.];
            let expected = p.evaluate(false, |i| {
                if matches!(i, Input::Base) {
                    base
                } else {
                    param
                }
            })[0]
                .unwrap();
            assert_eq!(std::array::from_fn::<_, 4, _>(|i| base[i] * k[i]), expected);
        }
        graph.emission = Some(2);
        assert_eq!(graph.compile()?.base_multiplier([1.; 4]), None);
        graph.emission = None;
        for source in [Input::Detail, Input::Uv, Input::Base] {
            graph.nodes[1] = Node::Input(source);
            assert_eq!(graph.compile()?.base_multiplier([1.; 4]), None);
        }
        Ok(())
    }

    #[test]
    fn folds_constants_removes_unused_registers_and_slices_visibility() -> Result<()> {
        let graph = MaterialGraph {
            nodes: vec![
                Node::Constant([0.25; 4]),
                Node::Add(0, 0),
                Node::Input(Input::Albedo),
                Node::Input(Input::Detail),
                Node::Input(Input::Coverage),
                Node::Mix(2, 3, 1),
                Node::Channel(5, 2),
                Node::Mul(4, 1),
                Node::Input(Input::Emission),
            ],
            color: Some(5),
            properties: Some(6),
            opacity: Some(7),
            ..Default::default()
        };
        let code = graph.compile()?;
        let eval = |i| match i {
            Input::Albedo => [1., 0., 0.5, 1.],
            Input::Detail => [0., 1., 1., 1.],
            Input::Coverage => [0.8; 4],
            _ => unreachable!(),
        };
        assert_eq!(code.words[0][0], 7);
        assert_eq!(code.texture_mask(), 5);
        assert_eq!(code.words[code.visibility_offset() as usize][0], 3);
        assert_eq!(
            code.evaluate(false, eval),
            [
                Some([0.5, 0.5, 0.75, 1.]),
                Some([0.75; 4]),
                None,
                Some([0.4; 4])
            ]
        );
        assert_eq!(
            code.evaluate(true, eval),
            [None, None, None, Some([0.4; 4])]
        );
        Ok(())
    }
    #[test]
    fn rejects_cycles_bad_channels_missing_nodes_and_invalid_opacity() {
        for node in [
            Node::Add(0, 0),
            Node::Input(Input::Detail),
            Node::Channel(1, 5),
            Node::Saturate(9),
            Node::Constant([f32::INFINITY; 4]),
        ] {
            assert!(
                MaterialGraph {
                    nodes: vec![node, Node::Constant([1.; 4])],
                    opacity: Some(0),
                    ..Default::default()
                }
                .compile()
                .is_err()
            );
        }
        let mut nodes = vec![Node::Input(Input::Uv)];
        nodes.extend((0..MAX_REGISTERS).map(Node::Saturate));
        assert!(
            MaterialGraph {
                nodes,
                color: Some(MAX_REGISTERS),
                ..Default::default()
            }
            .compile()
            .is_err()
        );
    }
    #[test]
    fn optical_bounds_and_normal_incidence() {
        let mut layer = OpticalLayers::default();
        assert!((layer.reflectance() - 0.04).abs() < 1e-6);
        layer.ior = 1.;
        assert_eq!(layer.reflectance(), 0.);
        layer.transmission = f32::NAN;
        assert!(layer.validate().is_err());
    }
}
