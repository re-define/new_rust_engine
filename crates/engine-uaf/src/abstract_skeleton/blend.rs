//! UE6 UAF Abstract Blend Masks (`UUAFAbstractBlendMask`, `UAFSkeletonBlendMask`),
//! `FWeightValueBundle`, and `UUAFBlendProfile` (`TimeFactor` & `WeightFactor`).

use super::{AbstractSkeletonSetCollection, AttributeSchema, AttributeType, SetGuid};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

/// Per-value weight container (`UE::UAF::FWeightValueBundle`).
#[derive(Clone, Debug, Default)]
pub struct WeightValueBundle {
    pub bone_weights: Vec<f32>,
    pub attribute_weights: HashMap<Arc<str>, f32>,
}

impl WeightValueBundle {
    pub fn new(bone_count: usize, default_weight: f32) -> Self {
        Self {
            bone_weights: vec![default_weight; bone_count],
            attribute_weights: HashMap::new(),
        }
    }

    pub fn init_weights(&mut self, weight: f32) {
        self.bone_weights.fill(weight);
        for w in self.attribute_weights.values_mut() {
            *w = weight;
        }
    }
}

/// One set weight entry inside an `AbstractBlendMask` (`FUAFNamedSetWeight`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NamedSetWeight {
    pub set_guid: SetGuid,
    pub parent_set_guid: Option<SetGuid>,
    pub weight: f32,
    pub is_overridden: bool,
}

/// Skeleton-agnostic blend mask defined over an `AbstractSkeletonSetCollection`
/// (`UUAFAbstractBlendMask`). Child sets inherit their parent's weight unless `is_overridden`.
#[derive(Clone, Debug)]
pub struct AbstractBlendMask {
    set_collection: Arc<AbstractSkeletonSetCollection>,
    set_weights: Vec<NamedSetWeight>,
}

impl AbstractBlendMask {
    /// Builds an `AbstractBlendMask` from an authored map of `{ set_name -> weight }`,
    /// propagating parent set weights topologically to non-overridden descendant sets.
    pub fn from_set_weights(
        set_collection: Arc<AbstractSkeletonSetCollection>,
        default_weight: f32,
        overrides: &HashMap<String, f32>,
    ) -> Result<Self> {
        ensure!(
            (0.0..=1.0).contains(&default_weight),
            "invalid default abstract mask weight"
        );
        for (name, &w) in overrides {
            ensure!(
                (0.0..=1.0).contains(&w),
                "invalid weight {w} for set '{name}'"
            );
            ensure!(
                set_collection.has_set_name(name),
                "unknown abstract skeleton set '{name}' in blend mask"
            );
        }
        let hierarchy = set_collection.set_hierarchy();
        let mut resolved = HashMap::<SetGuid, f32>::with_capacity(hierarchy.len());
        let mut set_weights = Vec::with_capacity(hierarchy.len());
        for set in hierarchy {
            let (weight, is_overridden) = if let Some(&w) = overrides.get(set.name.as_ref()) {
                (w, true)
            } else if let Some(parent) = set.parent_guid
                && let Some(&pw) = resolved.get(&parent)
            {
                (pw, false)
            } else {
                (default_weight, false)
            };
            resolved.insert(set.guid, weight);
            set_weights.push(NamedSetWeight {
                set_guid: set.guid,
                parent_set_guid: set.parent_guid,
                weight,
                is_overridden,
            });
        }
        Ok(Self {
            set_collection,
            set_weights,
        })
    }

    pub fn set_collection(&self) -> &Arc<AbstractSkeletonSetCollection> {
        &self.set_collection
    }

    pub fn set_weights(&self) -> &[NamedSetWeight] {
        &self.set_weights
    }

    /// Mirrors `UUAFAbstractBlendMask::PopulateWeightsBundle`:
    /// writes per-bone and per-attribute weights onto `out` for any concrete skeleton baked
    /// into `schema`. Uncovered attributes keep weight `1.0`.
    pub fn populate_weights_bundle(
        &self,
        schema: &AttributeSchema,
        lod: usize,
        out: &mut WeightValueBundle,
    ) {
        out.bone_weights.resize(schema.bone_count(), 1.0);
        out.init_weights(1.0);
        // Visit in topological parent-before-child order so child overrides win over parents.
        for entry in &self.set_weights {
            let Some(named_set) = schema.find_named_set_by_guid(entry.set_guid, lod) else {
                continue;
            };
            if let Some(bones) = named_set.bone_set() {
                for i in 0..bones.len() {
                    if let Some(bind_idx) =
                        bones.get_binding_index(super::AttributeSetIndex(i as u16))
                        && let Some(slot) = out.bone_weights.get_mut(bind_idx.as_usize())
                    {
                        *slot = entry.weight;
                    }
                }
            }
            for typed in named_set.typed_sets() {
                if typed.attribute_type() == AttributeType::BoneTransform {
                    continue;
                }
                for name in typed.names() {
                    out.attribute_weights.insert(name.clone(), entry.weight);
                }
            }
        }
    }
}

/// Concrete skeleton blend mask with optional hierarchy propagation (`UAFSkeletonBlendMask`).
#[derive(Clone, Debug)]
pub struct SkeletonBlendMask {
    pub default_weight: f32,
    pub bone_weights: Vec<f32>,
}

impl SkeletonBlendMask {
    pub fn compile(
        default_weight: f32,
        bones: &[String],
        parents: Option<&[Option<u16>]>,
        overrides: &HashMap<String, f32>,
        propagate: bool,
    ) -> Result<Self> {
        ensure!(
            (0.0..=1.0).contains(&default_weight),
            "invalid skeleton blend mask default"
        );
        let mut explicit = vec![None; bones.len()];
        for (name, &w) in overrides {
            ensure!((0.0..=1.0).contains(&w), "invalid weight for bone '{name}'");
            let idx = bones
                .iter()
                .position(|b| b == name)
                .with_context(|| format!("unknown bone '{name}' in skeleton blend mask"))?;
            explicit[idx] = Some(w);
        }
        let mut bone_weights = vec![default_weight; bones.len()];
        for i in 0..bones.len() {
            if let Some(w) = explicit[i] {
                bone_weights[i] = w;
            } else if propagate
                && let Some(p) = parents.and_then(|ps| ps.get(i).copied().flatten())
                && usize::from(p) < i
            {
                bone_weights[i] = bone_weights[usize::from(p)];
            }
        }
        Ok(Self {
            default_weight,
            bone_weights,
        })
    }
}

/// Blend profile mode (`EUAFBlendProfileType`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendProfileType {
    /// Each factor scales the blend duration for that bone (`t / scale`).
    #[default]
    TimeFactor,
    /// Each factor scales the blend alpha rate (`(alpha * factor).clamp(0, 1)`).
    WeightFactor,
}
