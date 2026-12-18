//! Abstract Skeleton Label & Set Collections (`UAbstractSkeletonLabelCollection`,
//! `UAbstractSkeletonSetCollection`, `FUAFLabelReference`, `FUAFSetReference`, `FUAFLabelBinding`).

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

/// Stable 128-bit identifier for a semantic label (`FUAFLabelGuid`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct LabelGuid(pub u128);

impl LabelGuid {
    pub fn from_name(name: &str) -> Self {
        Self(fnv1a_128(b"uaf.label:", name.as_bytes()))
    }

    pub fn is_valid(self) -> bool {
        self.0 != 0
    }
}

/// Stable 128-bit identifier for a semantic attribute/bone set (`FUAFSetGuid`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct SetGuid(pub u128);

impl SetGuid {
    pub fn from_name(name: &str) -> Self {
        Self(fnv1a_128(b"uaf.set:", name.as_bytes()))
    }

    pub fn is_valid(self) -> bool {
        self.0 != 0
    }
}

fn fnv1a_128(domain: &[u8], bytes: &[u8]) -> u128 {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut h = OFFSET;
    for &b in domain.iter().chain(bytes) {
        h ^= u128::from(b);
        h = h.wrapping_mul(PRIME);
    }
    if h == 0 { 1 } else { h }
}

/// Built-in UAF attribute types (`EngineAttributes.h` / `BuiltInAttributeTypes.h`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AttributeType {
    #[default]
    BoneTransform,
    Transform,
    Float,
    Integer,
    Vector,
    Quaternion,
    Bool,
}

/// One typed semantic label inside an `AbstractSkeletonLabelCollection` (`FUAFLabel`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbstractLabel {
    pub guid: LabelGuid,
    pub label: Arc<str>,
    pub attribute_type: AttributeType,
}

/// Skeleton-agnostic semantic label asset (`UAbstractSkeletonLabelCollection`).
#[derive(Clone, Debug, Default)]
pub struct AbstractSkeletonLabelCollection {
    labels: Vec<AbstractLabel>,
    by_guid: HashMap<LabelGuid, usize>,
    by_name: HashMap<Arc<str>, usize>,
}

impl AbstractSkeletonLabelCollection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_label(
        &mut self,
        label: impl Into<Arc<str>>,
        attribute_type: AttributeType,
    ) -> Result<LabelGuid> {
        let label: Arc<str> = label.into();
        ensure!(!label.trim().is_empty(), "empty abstract skeleton label");
        let guid = LabelGuid::from_name(&label);
        self.add_label_with_guid(guid, label, attribute_type)
    }

    pub fn add_label_with_guid(
        &mut self,
        guid: LabelGuid,
        label: impl Into<Arc<str>>,
        attribute_type: AttributeType,
    ) -> Result<LabelGuid> {
        let label: Arc<str> = label.into();
        ensure!(guid.is_valid(), "invalid label guid");
        ensure!(
            !self.by_guid.contains_key(&guid) && !self.by_name.contains_key(&label),
            "duplicate abstract skeleton label '{label}'"
        );
        let index = self.labels.len();
        self.by_guid.insert(guid, index);
        self.by_name.insert(label.clone(), index);
        self.labels.push(AbstractLabel {
            guid,
            label,
            attribute_type,
        });
        Ok(guid)
    }

    pub fn labels(&self) -> &[AbstractLabel] {
        &self.labels
    }

    pub fn has_label_guid(&self, guid: LabelGuid) -> bool {
        self.by_guid.contains_key(&guid)
    }

    pub fn has_label_name(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    pub fn find_label_guid(&self, name: &str) -> Option<LabelGuid> {
        self.by_name.get(name).map(|&i| self.labels[i].guid)
    }

    pub fn find_label_name(&self, guid: LabelGuid) -> Option<&str> {
        self.by_guid
            .get(&guid)
            .map(|&i| self.labels[i].label.as_ref())
    }

    pub fn find_label_type(&self, guid: LabelGuid) -> Option<AttributeType> {
        self.by_guid
            .get(&guid)
            .map(|&i| self.labels[i].attribute_type)
    }

    pub fn reference(&self, collection: &Arc<Self>, name: &str) -> Option<LabelReference> {
        let guid = self.find_label_guid(name)?;
        Some(LabelReference {
            collection: collection.clone(),
            guid,
        })
    }
}

/// Stable reference to one label inside a collection (`FUAFLabelReference`).
#[derive(Clone, Debug)]
pub struct LabelReference {
    pub collection: Arc<AbstractSkeletonLabelCollection>,
    pub guid: LabelGuid,
}

impl LabelReference {
    pub fn find_name(&self) -> Option<&str> {
        self.collection.find_label_name(self.guid)
    }

    pub fn find_type(&self) -> Option<AttributeType> {
        self.collection.find_label_type(self.guid)
    }

    pub fn is_valid(&self) -> bool {
        self.guid.is_valid() && self.collection.has_label_guid(self.guid)
    }
}

/// Typed label pin binding (`FUAFLabelBinding` / `FUAFBoneTransformLabelBinding`).
#[derive(Clone, Debug)]
pub struct LabelBinding {
    pub reference: LabelReference,
    pub required_type: AttributeType,
}

impl LabelBinding {
    pub fn bone(reference: LabelReference) -> Result<Self> {
        Self::new(reference, AttributeType::BoneTransform)
    }

    pub fn new(reference: LabelReference, required_type: AttributeType) -> Result<Self> {
        ensure!(reference.is_valid(), "invalid label reference");
        ensure!(
            reference.find_type() == Some(required_type),
            "label '{}' type {:?} does not match required {:?}",
            reference.find_name().unwrap_or("<unknown>"),
            reference.find_type(),
            required_type
        );
        Ok(Self {
            reference,
            required_type,
        })
    }
}

/// One hierarchical set inside an `AbstractSkeletonSetCollection` (`FUAFSet`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbstractSet {
    pub guid: SetGuid,
    pub parent_guid: Option<SetGuid>,
    pub name: Arc<str>,
}

/// Hierarchical skeleton-agnostic named set collection (`UAbstractSkeletonSetCollection`).
/// Maintains sets in strict topological parent-before-child order.
#[derive(Clone, Debug, Default)]
pub struct AbstractSkeletonSetCollection {
    sets: Vec<AbstractSet>,
    by_guid: HashMap<SetGuid, usize>,
    by_name: HashMap<Arc<str>, usize>,
}

impl AbstractSkeletonSetCollection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_set(
        &mut self,
        name: impl Into<Arc<str>>,
        parent_guid: Option<SetGuid>,
    ) -> Result<SetGuid> {
        let name: Arc<str> = name.into();
        ensure!(!name.trim().is_empty(), "empty abstract skeleton set name");
        let guid = SetGuid::from_name(&name);
        self.add_set_with_guid(guid, name, parent_guid)
    }

    pub fn add_set_with_guid(
        &mut self,
        guid: SetGuid,
        name: impl Into<Arc<str>>,
        parent_guid: Option<SetGuid>,
    ) -> Result<SetGuid> {
        let name: Arc<str> = name.into();
        ensure!(guid.is_valid(), "invalid set guid");
        ensure!(
            !self.by_guid.contains_key(&guid) && !self.by_name.contains_key(&name),
            "duplicate abstract skeleton set '{name}'"
        );
        if let Some(parent) = parent_guid {
            ensure!(
                self.by_guid.contains_key(&parent),
                "unknown parent set for '{name}'"
            );
        }
        let index = self.sets.len();
        self.by_guid.insert(guid, index);
        self.by_name.insert(name.clone(), index);
        self.sets.push(AbstractSet {
            guid,
            parent_guid,
            name,
        });
        Ok(guid)
    }

    /// Sets in strict topological parent-before-child order (`GetSetHierarchy`).
    pub fn set_hierarchy(&self) -> &[AbstractSet] {
        &self.sets
    }

    pub fn has_set_name(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    pub fn has_set_guid(&self, guid: SetGuid) -> bool {
        self.by_guid.contains_key(&guid)
    }

    pub fn find_set(&self, guid: SetGuid) -> Option<&AbstractSet> {
        self.by_guid.get(&guid).map(|&i| &self.sets[i])
    }

    pub fn find_set_name(&self, guid: SetGuid) -> Option<&str> {
        self.find_set(guid).map(|s| s.name.as_ref())
    }

    pub fn find_set_guid(&self, name: &str) -> Option<SetGuid> {
        self.by_name.get(name).map(|&i| self.sets[i].guid)
    }

    /// Strict descendant check (`IsDescendantOf`: a set is not a descendant of itself).
    pub fn is_descendant_of(&self, set_guid: SetGuid, ancestor_guid: SetGuid) -> bool {
        let mut cursor = self.find_set(set_guid).and_then(|s| s.parent_guid);
        while let Some(parent) = cursor {
            if parent == ancestor_guid {
                return true;
            }
            cursor = self.find_set(parent).and_then(|s| s.parent_guid);
        }
        false
    }

    pub fn is_sibling_of(&self, a: SetGuid, b: SetGuid) -> bool {
        a != b
            && match (self.find_set(a), self.find_set(b)) {
                (Some(sa), Some(sb)) => sa.parent_guid == sb.parent_guid,
                _ => false,
            }
    }

    pub fn reference(&self, collection: &Arc<Self>, name: &str) -> Option<SetReference> {
        let guid = self.find_set_guid(name)?;
        Some(SetReference {
            collection: collection.clone(),
            guid,
        })
    }
}

/// Stable reference to one set inside a collection (`FUAFSetReference`).
#[derive(Clone, Debug)]
pub struct SetReference {
    pub collection: Arc<AbstractSkeletonSetCollection>,
    pub guid: SetGuid,
}

impl SetReference {
    pub fn find_name(&self) -> Option<&str> {
        self.collection.find_set_name(self.guid)
    }

    pub fn is_valid(&self) -> bool {
        self.guid.is_valid() && self.collection.has_set_guid(self.guid)
    }
}
