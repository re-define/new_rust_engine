//! Baked `AttributeSchema`, `NamedSetSchema`, and `TypedSetSchema` across LOD levels.
//! Mirrors `UAF/Public/UAF/Attributes/UAFAttributeSchema.h`, `NamedSetSchema.h`, and `TypedSetSchema.h`.

use super::{AbstractSkeletonSetBinding, AttributeType, SetGuid, TranslationRetargetMode};
use std::{collections::HashMap, sync::Arc};

/// Dense index of an attribute inside a `TypedSetSchema` (`FAttributeSetIndex`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AttributeSetIndex(pub u16);

impl AttributeSetIndex {
    pub const INVALID: Self = Self(u16::MAX);
    pub fn is_valid(self) -> bool {
        self.0 != u16::MAX
    }
    pub fn as_usize(self) -> usize {
        usize::from(self.0)
    }
}

/// Stable index of an attribute inside the root binding (`FAttributeBindingIndex`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AttributeBindingIndex(pub u16);

impl AttributeBindingIndex {
    pub const INVALID: Self = Self(u16::MAX);
    pub fn is_valid(self) -> bool {
        self.0 != u16::MAX
    }
    pub fn as_usize(self) -> usize {
        usize::from(self.0)
    }
}

/// Baked per-type attribute table inside one `NamedSetSchema` at one LOD (`FTypedSetSchema`).
#[derive(Clone, Debug)]
pub struct TypedSetSchema {
    attribute_type: AttributeType,
    lod: usize,
    names: Box<[Arc<str>]>,
    binding_indices: Box<[AttributeBindingIndex]>,
    parent_indices: Box<[Option<AttributeSetIndex>]>,
    binding_to_set: HashMap<AttributeBindingIndex, AttributeSetIndex>,
    name_to_set: HashMap<Arc<str>, AttributeSetIndex>,
}

impl TypedSetSchema {
    pub fn attribute_type(&self) -> AttributeType {
        self.attribute_type
    }

    pub fn lod(&self) -> usize {
        self.lod
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn find_index(&self, name: &str) -> Option<AttributeSetIndex> {
        self.name_to_set.get(name).copied()
    }

    pub fn get_index(&self, binding_index: AttributeBindingIndex) -> Option<AttributeSetIndex> {
        self.binding_to_set.get(&binding_index).copied()
    }

    pub fn get_binding_index(&self, set_index: AttributeSetIndex) -> Option<AttributeBindingIndex> {
        self.binding_indices.get(set_index.as_usize()).copied()
    }

    pub fn get_parent_index(&self, set_index: AttributeSetIndex) -> Option<AttributeSetIndex> {
        self.parent_indices
            .get(set_index.as_usize())
            .copied()
            .flatten()
    }

    pub fn get_name(&self, set_index: AttributeSetIndex) -> Option<&str> {
        self.names.get(set_index.as_usize()).map(AsRef::as_ref)
    }

    pub fn names(&self) -> &[Arc<str>] {
        &self.names
    }
}

/// Baked named set at a specific LOD containing one `TypedSetSchema` per attribute type
/// (`FNamedSetSchema`).
#[derive(Clone, Debug)]
pub struct NamedSetSchema {
    guid: SetGuid,
    name: Arc<str>,
    lod: usize,
    typed_sets: Vec<TypedSetSchema>,
    retarget_modes: Box<[TranslationRetargetMode]>,
}

impl NamedSetSchema {
    pub fn guid(&self) -> SetGuid {
        self.guid
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn lod(&self) -> usize {
        self.lod
    }

    pub fn typed_sets(&self) -> &[TypedSetSchema] {
        &self.typed_sets
    }

    pub fn find_typed_set(&self, ty: AttributeType) -> Option<&TypedSetSchema> {
        self.typed_sets.iter().find(|s| s.attribute_type == ty)
    }

    pub fn bone_set(&self) -> Option<&TypedSetSchema> {
        self.find_typed_set(AttributeType::BoneTransform)
    }

    /// Baked per-bone `TranslationRetargetMode` indexed by the bone `TypedSetSchema`'s `AttributeSetIndex`.
    pub fn retarget_modes(&self) -> &[TranslationRetargetMode] {
        &self.retarget_modes
    }
}

/// Baked attribute schema resolving an `AbstractSkeletonSetBinding` against a concrete skeleton
/// across one or more LODs (`UUAFAttributeSchema::MakeAttributeSchema`).
#[derive(Clone, Debug)]
pub struct AttributeSchema {
    num_lods: usize,
    /// Stored as `[set_index * num_lods + lod]` in topological set order.
    named_sets: Vec<NamedSetSchema>,
    name_to_set: HashMap<Arc<str>, usize>,
    guid_to_set: HashMap<SetGuid, usize>,
    bone_count: usize,
}

impl AttributeSchema {
    /// Bakes a concrete `AttributeSchema` for `(binding, bone_names, parents, lod_bone_indices)`.
    /// Each entry in `lod_bone_indices` is the retained concrete bone indices for that LOD;
    /// if empty, a single full LOD 0 covering `0..bone_names.len()` is baked.
    pub fn bake(
        binding: &AbstractSkeletonSetBinding,
        bone_names: &[String],
        parents: Option<&[Option<u16>]>,
        lod_bone_indices: &[&[usize]],
    ) -> Self {
        let full_lod: Vec<usize> = (0..bone_names.len()).collect();
        let lods: Vec<&[usize]> = if lod_bone_indices.is_empty() {
            vec![full_lod.as_slice()]
        } else {
            lod_bone_indices.to_vec()
        };
        let num_lods = lods.len();
        let collection = binding.set_collection();
        let hierarchy = collection.set_hierarchy();

        // Map concrete bone name -> (bone index, assigned SetGuid, TranslationRetargetMode).
        let mut bone_info: HashMap<&str, (usize, SetGuid, TranslationRetargetMode)> =
            HashMap::with_capacity(bone_names.len());
        let root_guid = hierarchy.first().map(|s| s.guid).unwrap_or_default();
        for (i, name) in bone_names.iter().enumerate() {
            bone_info.insert(
                name.as_str(),
                (i, root_guid, TranslationRetargetMode::Skeleton),
            );
        }
        for b in binding.bone_bindings() {
            if let Some(entry) = bone_info.get_mut(b.bone_name.as_ref()) {
                entry.1 = b.set_guid;
                entry.2 = b.retarget_mode;
            }
        }

        // Collect all non-bone attributes in stable order.
        let mut attr_types: Vec<AttributeType> = vec![AttributeType::BoneTransform];
        for a in binding.attribute_bindings() {
            if !attr_types.contains(&a.attribute_type) {
                attr_types.push(a.attribute_type);
            }
        }

        let mut named_sets = Vec::with_capacity(hierarchy.len() * num_lods);
        let mut name_to_set = HashMap::with_capacity(hierarchy.len());
        let mut guid_to_set = HashMap::with_capacity(hierarchy.len());

        for (set_idx, set) in hierarchy.iter().enumerate() {
            name_to_set.insert(set.name.clone(), set_idx);
            guid_to_set.insert(set.guid, set_idx);

            for (lod, retained) in lods.iter().enumerate() {
                // A named set contains attributes assigned directly to `set.guid` OR to any descendant set.
                let mut bone_names_in_set = Vec::new();
                let mut bone_binding_indices = Vec::new();
                let mut bone_retargets = Vec::new();
                let mut bone_binding_to_set = HashMap::new();
                let mut bone_name_to_set = HashMap::new();

                for &concrete_idx in *retained {
                    if concrete_idx >= bone_names.len() {
                        continue;
                    }
                    let bname = &bone_names[concrete_idx];
                    let &(_, assigned, retarget) = &bone_info[bname.as_str()];
                    if assigned == set.guid || collection.is_descendant_of(assigned, set.guid) {
                        let local_idx = AttributeSetIndex(bone_names_in_set.len() as u16);
                        let bind_idx = AttributeBindingIndex(concrete_idx as u16);
                        let arc_name: Arc<str> = bname.as_str().into();
                        bone_binding_to_set.insert(bind_idx, local_idx);
                        bone_name_to_set.insert(arc_name.clone(), local_idx);
                        bone_names_in_set.push(arc_name);
                        bone_binding_indices.push(bind_idx);
                        bone_retargets.push(retarget);
                    }
                }
                let bone_parents: Vec<Option<AttributeSetIndex>> = bone_binding_indices
                    .iter()
                    .map(|bind_idx| {
                        let parent_concrete = parents
                            .and_then(|ps| ps.get(bind_idx.as_usize()).copied().flatten())?;
                        bone_binding_to_set
                            .get(&AttributeBindingIndex(parent_concrete))
                            .copied()
                    })
                    .collect();

                let mut typed_sets = vec![TypedSetSchema {
                    attribute_type: AttributeType::BoneTransform,
                    lod,
                    names: bone_names_in_set.into_boxed_slice(),
                    binding_indices: bone_binding_indices.into_boxed_slice(),
                    parent_indices: bone_parents.into_boxed_slice(),
                    binding_to_set: bone_binding_to_set,
                    name_to_set: bone_name_to_set,
                }];

                for &ty in &attr_types[1..] {
                    let mut names = Vec::new();
                    let mut bindings = Vec::new();
                    let mut b2s = HashMap::new();
                    let mut n2s = HashMap::new();
                    for (global_idx, a) in binding.attribute_bindings().iter().enumerate() {
                        if a.attribute_type == ty
                            && (a.set_guid == set.guid
                                || collection.is_descendant_of(a.set_guid, set.guid))
                        {
                            let local_idx = AttributeSetIndex(names.len() as u16);
                            let bind_idx = AttributeBindingIndex(global_idx as u16);
                            b2s.insert(bind_idx, local_idx);
                            n2s.insert(a.attribute_name.clone(), local_idx);
                            names.push(a.attribute_name.clone());
                            bindings.push(bind_idx);
                        }
                    }
                    let count = names.len();
                    typed_sets.push(TypedSetSchema {
                        attribute_type: ty,
                        lod,
                        names: names.into_boxed_slice(),
                        binding_indices: bindings.into_boxed_slice(),
                        parent_indices: vec![None; count].into_boxed_slice(),
                        binding_to_set: b2s,
                        name_to_set: n2s,
                    });
                }

                named_sets.push(NamedSetSchema {
                    guid: set.guid,
                    name: set.name.clone(),
                    lod,
                    typed_sets,
                    retarget_modes: bone_retargets.into_boxed_slice(),
                });
            }
        }

        Self {
            num_lods,
            named_sets,
            name_to_set,
            guid_to_set,
            bone_count: bone_names.len(),
        }
    }

    pub fn num_lods(&self) -> usize {
        self.num_lods
    }

    pub fn bone_count(&self) -> usize {
        self.bone_count
    }

    pub fn find_named_set(&self, name: &str, lod: usize) -> Option<&NamedSetSchema> {
        let &idx = self.name_to_set.get(name)?;
        let lod = lod.min(self.num_lods.saturating_sub(1));
        self.named_sets.get(idx * self.num_lods + lod)
    }

    pub fn find_named_set_by_guid(&self, guid: SetGuid, lod: usize) -> Option<&NamedSetSchema> {
        let &idx = self.guid_to_set.get(&guid)?;
        let lod = lod.min(self.num_lods.saturating_sub(1));
        self.named_sets.get(idx * self.num_lods + lod)
    }

    pub fn root_set(&self, lod: usize) -> Option<&NamedSetSchema> {
        let lod = lod.min(self.num_lods.saturating_sub(1));
        self.named_sets.get(lod)
    }
}
