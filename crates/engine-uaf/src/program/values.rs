//! Typed pose channels. A schema and its defaults live in the compiled graph.
//! Cache and previous-pose reads share immutable data until the first write.
use super::EvaluationGraph;
use crate::CompactPose;
use anyhow::{Context, Result, ensure};
use glam::Vec3;
use serde::Deserialize;
use std::{collections::BTreeMap, marker::PhantomData, sync::Arc};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Value {
    Float(f32),
    Flag(bool),
    Vector(Vec3),
}
impl Value {
    fn valid(self) -> bool {
        match self {
            Self::Float(x) => x.is_finite(),
            Self::Vector(v) => v.is_finite(),
            Self::Flag(_) => true,
        }
    }
    fn mix(self, other: Self, t: f32) -> Self {
        match (self, other) {
            (Self::Float(a), Self::Float(b)) => Self::Float(a * (1. - t) + b * t),
            (Self::Vector(a), Self::Vector(b)) => Self::Vector(a.lerp(b, t)),
            (Self::Flag(a), Self::Flag(b)) => Self::Flag(if t >= 0.5 { b } else { a }),
            _ => unreachable!("checked channel kinds"),
        }
    }
}

mod sealed {
    pub trait Sealed {}
}
pub trait ChannelType: sealed::Sealed + Copy {
    fn read(value: Value) -> Option<Self>;
    fn value(self) -> Value;
}
macro_rules! channel_type {
    ($ty:ty,$tag:ident) => {
        impl sealed::Sealed for $ty {}
        impl ChannelType for $ty {
            fn read(value: Value) -> Option<Self> {
                if let Value::$tag(x) = value {
                    Some(x)
                } else {
                    None
                }
            }
            fn value(self) -> Value {
                Value::$tag(self)
            }
        }
    };
}
channel_type!(f32, Float);
channel_type!(bool, Flag);
channel_type!(Vec3, Vector);

#[derive(Clone, Copy, Debug)]
pub struct Channel<T> {
    graph: u64,
    index: usize,
    kind: PhantomData<T>,
}
impl<T: ChannelType> Channel<T> {
    pub fn get(self, pose: &CompactPose) -> Option<T> {
        let values = &pose.values;
        let layout = values.layout.as_ref()?;
        if layout.graph != self.graph {
            return None;
        }
        T::read(values.read(layout)[self.index])
    }
    pub fn set(self, pose: &mut CompactPose, x: T) -> bool {
        let values = &mut pose.values;
        let Some(layout) = &values.layout else {
            return false;
        };
        let v = x.value();
        if layout.graph != self.graph || !layout.valid(self.index, v) {
            return false;
        }
        values.write()[self.index] = v;
        true
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Role {
    #[default]
    Attribute,
    Translation,
    Scale,
    RightHand,
    LeftHand,
    RightFoot,
    LeftFoot,
}
impl Role {
    fn contact(self) -> Option<usize> {
        match self {
            Self::RightHand => Some(0),
            Self::LeftHand => Some(1),
            Self::RightFoot => Some(2),
            Self::LeftFoot => Some(3),
            _ => None,
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    default: Value,
    bone: Option<String>,
    #[serde(default)]
    role: Role,
}
#[derive(Default, Debug)]
struct Joint {
    translation: Option<usize>,
    scale: Option<usize>,
}
#[derive(Debug)]
pub(super) struct Schema {
    graph: u64,
    keys: BTreeMap<String, usize>,
    defaults: Vec<Value>,
    masks: Vec<Option<usize>>,
    roles: Vec<Role>,
    joints: Vec<Joint>,
    contacts: [Option<usize>; 4],
}
impl Schema {
    pub(super) fn contributes(&self, weights: Option<&[f32]>) -> bool {
        self.masks
            .iter()
            .any(|bone| bone.zip(weights).is_none_or(|(i, w)| w[i] > 0.))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.defaults.is_empty()
    }

    pub fn compile(
        graph: u64,
        specs: BTreeMap<String, Spec>,
        bones: &[String],
        label_binding: Option<&crate::AbstractSkeletonLabelBinding>,
    ) -> Result<Arc<Self>> {
        let mut layout = Self {
            graph,
            keys: BTreeMap::new(),
            defaults: Vec::new(),
            masks: Vec::new(),
            roles: Vec::new(),
            joints: Vec::new(),
            contacts: [None; 4],
        };
        for (name, s) in specs {
            ensure!(!name.trim().is_empty(), "empty channel name");
            let bone = s
                .bone
                .as_ref()
                .map(|key| {
                    crate::abstract_skeleton::resolve_bone_or_label(label_binding, key, bones)
                        .with_context(|| format!("unknown channel bone or label {key}"))
                })
                .transpose()?;
            let index = layout.defaults.len();
            if let Some(slot) = s.role.contact() {
                ensure!(
                    matches!(s.default, Value::Float(_))
                        && layout.contacts[slot].replace(index).is_none(),
                    "contact '{name}' requires a unique scalar"
                );
            } else if s.role != Role::Attribute {
                let joint = bone.context("transform channel requires a bone")?;
                ensure!(
                    matches!(s.default, Value::Vector(_)),
                    "transform channel requires a vector"
                );
                layout.joints.resize_with(bones.len(), Joint::default);
                let target = if s.role == Role::Translation {
                    &mut layout.joints[joint].translation
                } else {
                    &mut layout.joints[joint].scale
                };
                ensure!(
                    target.replace(index).is_none(),
                    "duplicate transform channel for {name}"
                );
            }
            layout.defaults.push(s.default);
            layout.masks.push(bone);
            layout.roles.push(s.role);
            ensure!(layout.valid(index, s.default), "invalid default for {name}");
            layout.keys.insert(name, index);
        }
        Ok(Arc::new(layout))
    }
    fn valid(&self, i: usize, value: Value) -> bool {
        value.valid()
            && std::mem::discriminant(&value) == std::mem::discriminant(&self.defaults[i])
            && (self.roles[i] != Role::Scale
                || matches!(value,Value::Vector(v) if v.min_element()>0.))
    }
    pub fn channel<T: ChannelType>(&self, name: &str) -> Option<Channel<T>> {
        let index = *self.keys.get(name)?;
        T::read(self.defaults[index])?;
        Some(Channel {
            graph: self.graph,
            index,
            kind: PhantomData,
        })
    }
}
impl EvaluationGraph {
    pub fn channel<T: ChannelType>(&self, name: &str) -> Option<Channel<T>> {
        self.schema.channel(name)
    }
}

/// Empty for graphs using only rotations and hip translation.
#[derive(Default, Clone, Debug)]
pub struct PoseValues {
    layout: Option<Arc<Schema>>,
    data: Option<Arc<Vec<Value>>>,
}
impl PoseValues {
    fn read<'a>(&'a self, layout: &'a Schema) -> &'a [Value] {
        self.data.as_deref().unwrap_or(&layout.defaults)
    }
    fn write(&mut self) -> &mut [Value] {
        let data = self.data.get_or_insert_with(|| {
            Arc::new(
                self.layout
                    .as_ref()
                    .expect("bound channel")
                    .defaults
                    .clone(),
            )
        });
        Arc::make_mut(data).as_mut_slice()
    }
    pub(super) fn reset(&mut self, schema: &Arc<Schema>) {
        if schema.defaults.is_empty() {
            *self = Self::default();
            return;
        }
        self.layout = Some(schema.clone());
        if let Some(values) = self.data.as_mut().and_then(Arc::get_mut) {
            values.clone_from(&schema.defaults);
        } else {
            self.data = None;
        }
    }
    pub(super) fn ensure_layout(&mut self, schema: &Arc<Schema>) {
        if self
            .layout
            .as_ref()
            .is_none_or(|layout| layout.graph != schema.graph)
        {
            self.reset(schema);
        }
    }
    pub(crate) fn interpolate(
        &mut self,
        from: &Self,
        weight: impl Fn(Option<usize>) -> f32,
        additive: bool,
    ) {
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        if from.layout.as_ref().is_none_or(|l| l.graph != layout.graph) {
            return;
        }
        if self.data.is_none() && from.data.is_none() {
            return;
        }
        let layout = layout.clone();
        let a = from.read(&layout);
        for (i, b) in self.write().iter_mut().enumerate() {
            let alpha = weight(layout.masks[i]);
            *b = if additive {
                match (a[i], *b, layout.defaults[i]) {
                    (Value::Float(base), Value::Float(delta), Value::Float(reference)) => {
                        Value::Float(base + (delta - reference) * alpha)
                    }
                    (Value::Vector(base), Value::Vector(delta), Value::Vector(reference))
                        if layout.roles[i] == Role::Scale =>
                    {
                        Value::Vector(base * Vec3::ONE.lerp(delta / reference, alpha))
                    }
                    (Value::Vector(base), Value::Vector(delta), Value::Vector(reference)) => {
                        Value::Vector(base + (delta - reference) * alpha)
                    }
                    _ => a[i].mix(*b, alpha),
                }
            } else {
                a[i].mix(*b, alpha)
            };
        }
    }
    /// Right palm, left palm, right sole, left sole. Missing channels pass
    /// through the contact solver's authored weight.
    pub fn contact_weights(&self) -> [f32; 4] {
        let Some(layout) = self.layout.as_ref() else {
            return [1.; 4];
        };
        let values = self.read(layout);
        layout.contacts.map(|slot| {
            slot.and_then(|i| f32::read(values[i]))
                .unwrap_or(1.)
                .clamp(0., 1.)
        })
    }
    pub(crate) fn transform(&self, joint: usize) -> Option<(Vec3, Vec3)> {
        let layout = self.layout.as_ref()?;
        let entry = layout.joints.get(joint)?;
        let values = self.read(layout);
        let read = |index: usize| Vec3::read(values[index]).expect("validated transform");
        Some((
            entry.translation.map_or(Vec3::ZERO, read),
            entry.scale.map_or(Vec3::ONE, read),
        ))
    }
}

pub(super) type Tracks = BTreeMap<String, Vec<(f64, Value)>>;
pub(super) struct Track {
    index: usize,
    keys: Vec<(f64, Value)>,
}
impl Track {
    pub fn compile(specs: Tracks, schema: &Schema) -> Result<Vec<Self>> {
        specs
            .into_iter()
            .map(|(name, keys)| {
                let &index = schema
                    .keys
                    .get(&name)
                    .with_context(|| format!("unknown channel {name}"))?;
                ensure!(
                    !keys.is_empty()
                        && keys.windows(2).all(|p| p[0].0 < p[1].0)
                        && keys
                            .iter()
                            .all(|&(phase, v)| (0.0..=1.0).contains(&phase)
                                && schema.valid(index, v)),
                    "invalid key type, order or phase for {name}"
                );
                Ok(Self { index, keys })
            })
            .collect()
    }
    pub fn sample(&self, phase: f64, values: &mut PoseValues) {
        let end = self.keys.partition_point(|(t, _)| *t <= phase);
        let (t, a) = self.keys[end.saturating_sub(1)];
        let out = match self.keys.get(end) {
            Some(&(u, b)) if u > t && !matches!(a, Value::Flag(_)) => {
                a.mix(b, ((phase - t) / (u - t)).clamp(0., 1.) as f32)
            }
            _ => a,
        };
        values.write()[self.index] = out;
    }
}
