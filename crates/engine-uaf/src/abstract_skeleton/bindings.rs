//! Concrete Skeleton <-> Abstract Skeleton Bindings (`UAbstractSkeletonLabelBinding`,
//! `UAbstractSkeletonSetBinding`, `EUAFTranslationRetargetMode`) and default binding generator
//! (`UE::UAF::AbstractSkeleton::FUtils::GetOrCreateDefaultBindings`).

use super::collections::{
    AbstractSkeletonLabelCollection, AbstractSkeletonSetCollection, AttributeType, LabelGuid,
    SetGuid,
};
use anyhow::{Context, Result, ensure};
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

/// Per-bone translation retargeting mode (`UE::UAF::EUAFTranslationRetargetMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationRetargetMode {
    /// Use the translation directly from the animation data.
    Animation,
    /// Use the fixed translation from the target skeleton's reference/bind pose.
    #[default]
    Skeleton,
    /// Scale the authored translation length by target / source bind bone length ratio.
    AnimationScaled,
    /// Apply the difference between authored translation and source bind pose additively onto target bind pose.
    AnimationRelative,
    /// Apply orientation + length scaling relative to bind pose.
    OrientAndScale,
}

impl TranslationRetargetMode {
    /// Applies UE6 per-bone translation retargeting between a source clip bind pose and target skeleton bind pose.
    pub fn apply(
        self,
        authored_translation: Vec3,
        source_bind_translation: Vec3,
        target_bind_translation: Vec3,
    ) -> Vec3 {
        match self {
            Self::Animation => authored_translation,
            Self::Skeleton => target_bind_translation,
            Self::AnimationScaled => {
                let src_len = source_bind_translation.length();
                let tgt_len = target_bind_translation.length();
                if src_len > 1e-5 {
                    authored_translation * (tgt_len / src_len)
                } else {
                    target_bind_translation
                }
            }
            Self::AnimationRelative => {
                target_bind_translation + (authored_translation - source_bind_translation)
            }
            Self::OrientAndScale => {
                let src_len = source_bind_translation.length();
                let tgt_len = target_bind_translation.length();
                if src_len > 1e-5 && tgt_len > 1e-5 {
                    let q = Quat::from_rotation_arc(
                        source_bind_translation / src_len,
                        target_bind_translation / tgt_len,
                    );
                    (q * authored_translation) * (tgt_len / src_len)
                } else {
                    target_bind_translation
                }
            }
        }
    }
}

/// Binding of one semantic label to a concrete bone or attribute name (`FAbstractSkeleton_LabelBinding`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConcreteLabelBinding {
    pub label_guid: LabelGuid,
    pub label_name: Arc<str>,
    pub attribute_type: AttributeType,
    pub attribute_name: Arc<str>,
}

/// Maps labels from one or more `AbstractSkeletonLabelCollection`s onto a concrete skeleton
/// (`UAbstractSkeletonLabelBinding`).
#[derive(Clone, Debug, Default)]
pub struct AbstractSkeletonLabelBinding {
    collections: Vec<Arc<AbstractSkeletonLabelCollection>>,
    bindings: Vec<ConcreteLabelBinding>,
    by_guid: HashMap<LabelGuid, usize>,
    by_label: HashMap<Arc<str>, usize>,
    by_concrete: HashMap<Arc<str>, Vec<usize>>,
}

impl AbstractSkeletonLabelBinding {
    pub fn new(collections: Vec<Arc<AbstractSkeletonLabelCollection>>) -> Self {
        Self {
            collections,
            ..Default::default()
        }
    }

    pub fn bind_label(
        &mut self,
        label_name: &str,
        concrete_attribute: impl Into<Arc<str>>,
    ) -> Result<()> {
        let (guid, attr_type, canonical) = self
            .collections
            .iter()
            .find_map(|c| {
                let guid = c.find_label_guid(label_name)?;
                Some((
                    guid,
                    c.find_label_type(guid)?,
                    Arc::from(c.find_label_name(guid)?),
                ))
            })
            .with_context(|| format!("unknown abstract skeleton label '{label_name}'"))?;
        self.bind_guid(guid, canonical, attr_type, concrete_attribute)
    }

    pub fn bind_guid(
        &mut self,
        label_guid: LabelGuid,
        label_name: Arc<str>,
        attribute_type: AttributeType,
        concrete_attribute: impl Into<Arc<str>>,
    ) -> Result<()> {
        let attribute_name: Arc<str> = concrete_attribute.into();
        ensure!(
            !attribute_name.trim().is_empty(),
            "empty concrete attribute name"
        );
        if let Some(&idx) = self.by_guid.get(&label_guid) {
            let old_concrete = self.bindings[idx].attribute_name.clone();
            if let Some(list) = self.by_concrete.get_mut(&old_concrete) {
                list.retain(|&i| i != idx);
            }
            self.bindings[idx].attribute_name = attribute_name.clone();
            self.by_concrete
                .entry(attribute_name)
                .or_default()
                .push(idx);
            return Ok(());
        }
        let idx = self.bindings.len();
        self.by_guid.insert(label_guid, idx);
        self.by_label.insert(label_name.clone(), idx);
        self.by_concrete
            .entry(attribute_name.clone())
            .or_default()
            .push(idx);
        self.bindings.push(ConcreteLabelBinding {
            label_guid,
            label_name,
            attribute_type,
            attribute_name,
        });
        Ok(())
    }

    pub fn resolve_attribute_name(&self, guid: LabelGuid) -> Option<&str> {
        self.by_guid
            .get(&guid)
            .map(|&i| self.bindings[i].attribute_name.as_ref())
    }

    pub fn resolve_by_label_name(&self, label: &str) -> Option<&str> {
        self.by_label
            .get(label)
            .map(|&i| self.bindings[i].attribute_name.as_ref())
    }

    /// Resolves either an abstract label name OR a direct concrete bone name to a bone index.
    pub fn resolve_bone_index(&self, name_or_label: &str, bones: &[String]) -> Option<usize> {
        if let Some(concrete) = self.resolve_by_label_name(name_or_label)
            && let Some(idx) = bones.iter().position(|b| b == concrete)
        {
            return Some(idx);
        }
        bones.iter().position(|b| b == name_or_label)
    }

    /// Finds the semantic labels bound to a concrete bone/attribute name (used for cross-skeleton mapping).
    pub fn labels_for_concrete(
        &self,
        concrete: &str,
    ) -> impl Iterator<Item = &ConcreteLabelBinding> {
        self.by_concrete
            .get(concrete)
            .into_iter()
            .flat_map(|indices| indices.iter().map(|&i| &self.bindings[i]))
    }

    /// Maps each bone index of `source_bones` (with `source_binding`) to its matching bone index
    /// in `target_bones` (with `self`), first by exact concrete bone name and then by shared
    /// `AbstractSkeleton` semantic label GUID.
    pub fn map_bones_from(
        &self,
        source_bones: &[String],
        source_binding: &Self,
        target_bones: &[String],
    ) -> Vec<Option<usize>> {
        let target_lookup: HashMap<&str, usize> = target_bones
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i))
            .collect();
        source_bones
            .iter()
            .map(|src_name| {
                if let Some(&idx) = target_lookup.get(src_name.as_str()) {
                    return Some(idx);
                }
                for binding in source_binding.labels_for_concrete(src_name) {
                    if binding.attribute_type == AttributeType::BoneTransform
                        && let Some(target_concrete) =
                            self.resolve_attribute_name(binding.label_guid)
                        && let Some(&idx) = target_lookup.get(target_concrete)
                    {
                        return Some(idx);
                    }
                }
                None
            })
            .collect()
    }
}

/// Resolves a bone index from an optional `AbstractSkeletonLabelBinding`, falling back
/// to direct concrete bone lookup when no binding is present.
pub(crate) fn resolve_bone_or_label(
    label_binding: Option<&AbstractSkeletonLabelBinding>,
    name_or_label: &str,
    bones: &[String],
) -> Option<usize> {
    match label_binding {
        Some(lb) => lb.resolve_bone_index(name_or_label, bones),
        None => bones.iter().position(|b| b == name_or_label),
    }
}

/// Binding of one concrete bone to a set (`FAbstractSkeleton_BoneBinding`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoneSetBinding {
    pub set_guid: SetGuid,
    pub bone_name: Arc<str>,
    pub retarget_mode: TranslationRetargetMode,
}

/// Binding of one concrete non-bone attribute/curve to a set (`FAbstractSkeleton_AttributeBinding`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeSetBinding {
    pub set_guid: SetGuid,
    pub attribute_name: Arc<str>,
    pub attribute_type: AttributeType,
}

/// Binds concrete bones & attributes onto an `AbstractSkeletonSetCollection`
/// (`UAbstractSkeletonSetBinding`).
#[derive(Clone, Debug)]
pub struct AbstractSkeletonSetBinding {
    set_collection: Arc<AbstractSkeletonSetCollection>,
    bone_bindings: Vec<BoneSetBinding>,
    attribute_bindings: Vec<AttributeSetBinding>,
}

impl AbstractSkeletonSetBinding {
    pub fn new(set_collection: Arc<AbstractSkeletonSetCollection>) -> Self {
        Self {
            set_collection,
            bone_bindings: Vec::new(),
            attribute_bindings: Vec::new(),
        }
    }

    pub fn set_collection(&self) -> &Arc<AbstractSkeletonSetCollection> {
        &self.set_collection
    }

    pub fn bone_bindings(&self) -> &[BoneSetBinding] {
        &self.bone_bindings
    }

    pub fn attribute_bindings(&self) -> &[AttributeSetBinding] {
        &self.attribute_bindings
    }

    pub fn bind_bone(
        &mut self,
        set_name: &str,
        bone_name: impl Into<Arc<str>>,
        retarget_mode: TranslationRetargetMode,
    ) -> Result<()> {
        let set_guid = self
            .set_collection
            .find_set_guid(set_name)
            .with_context(|| format!("unknown abstract skeleton set '{set_name}'"))?;
        let bone_name: Arc<str> = bone_name.into();
        ensure!(
            !bone_name.trim().is_empty(),
            "empty bone name in set binding"
        );
        if let Some(existing) = self
            .bone_bindings
            .iter_mut()
            .find(|b| b.bone_name == bone_name)
        {
            existing.set_guid = set_guid;
            existing.retarget_mode = retarget_mode;
        } else {
            self.bone_bindings.push(BoneSetBinding {
                set_guid,
                bone_name,
                retarget_mode,
            });
        }
        Ok(())
    }

    pub fn bind_attribute(
        &mut self,
        set_name: &str,
        attribute_name: impl Into<Arc<str>>,
        attribute_type: AttributeType,
    ) -> Result<()> {
        let set_guid = self
            .set_collection
            .find_set_guid(set_name)
            .with_context(|| format!("unknown abstract skeleton set '{set_name}'"))?;
        let attribute_name: Arc<str> = attribute_name.into();
        ensure!(
            !attribute_name.trim().is_empty(),
            "empty attribute name in set binding"
        );
        self.attribute_bindings.push(AttributeSetBinding {
            set_guid,
            attribute_name,
            attribute_type,
        });
        Ok(())
    }
}

/// Optional JSON authoring asset (`abstract-skeleton.json`) for explicit label/set bindings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbstractSkeletonConfig {
    /// Semantic labels: `{ "RightHand": "wrist_r", ... }`
    #[serde(default)]
    pub labels: HashMap<String, String>,
    /// Set hierarchy: `{ "UpperBody": { "parent": "FullBody", "bones": [...], "retarget": "skeleton" } }`
    #[serde(default)]
    pub sets: HashMap<String, AbstractSetSpec>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbstractSetSpec {
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub bones: Vec<String>,
    #[serde(default)]
    pub retarget: TranslationRetargetMode,
}

/// Complete default or authored Abstract Skeleton bundle for a skeleton or `MotionBank`.
#[derive(Clone, Debug)]
pub struct DefaultAbstractSkeleton {
    pub label_collection: Arc<AbstractSkeletonLabelCollection>,
    pub set_collection: Arc<AbstractSkeletonSetCollection>,
    pub label_binding: Arc<AbstractSkeletonLabelBinding>,
    pub set_binding: Arc<AbstractSkeletonSetBinding>,
}

/// Standard semantic humanoid label names automatically bound by `create_default_bindings`.
pub const STANDARD_BONE_LABELS: &[&str] = &[
    "Root",
    "Pelvis",
    "Spine",
    "Chest",
    "Neck",
    "Head",
    "LeftThigh",
    "LeftCalf",
    "LeftFoot",
    "RightThigh",
    "RightCalf",
    "RightFoot",
    "LeftUpperArm",
    "LeftLowerArm",
    "LeftHand",
    "RightUpperArm",
    "RightLowerArm",
    "RightHand",
];

/// Mirrors `UE::UAF::AbstractSkeleton::FUtils::GetOrCreateDefaultBindings`:
/// generates canonical semantic label & set collections (`FullBody`, `LowerBody`, `UpperBody`,
/// `Spine`, `Head`, `LeftArm`, `RightArm`, `LeftLeg`, `RightLeg`) and binds any concrete skeleton
/// (Kimodo-SOMA, Mixamo, UE Mannequin, Pico, or custom), with optional JSON overrides.
pub fn create_default_bindings(
    bone_names: &[String],
    config: Option<&AbstractSkeletonConfig>,
) -> Result<DefaultAbstractSkeleton> {
    let mut labels = AbstractSkeletonLabelCollection::new();
    for &name in STANDARD_BONE_LABELS {
        labels.add_label(name, AttributeType::BoneTransform)?;
    }
    if let Some(cfg) = config {
        for label in cfg.labels.keys() {
            if !labels.has_label_name(label) {
                labels.add_label(label.as_str(), AttributeType::BoneTransform)?;
            }
        }
    }
    for bone in bone_names {
        if !labels.has_label_name(bone) {
            labels.add_label(bone.as_str(), AttributeType::BoneTransform)?;
        }
    }
    let label_collection = Arc::new(labels);

    let mut sets = AbstractSkeletonSetCollection::new();
    let full = sets.add_set("FullBody", None)?;
    let lower = sets.add_set("LowerBody", Some(full))?;
    let upper = sets.add_set("UpperBody", Some(full))?;
    sets.add_set("LeftLeg", Some(lower))?;
    sets.add_set("RightLeg", Some(lower))?;
    sets.add_set("Spine", Some(upper))?;
    sets.add_set("Head", Some(upper))?;
    sets.add_set("LeftArm", Some(upper))?;
    sets.add_set("RightArm", Some(upper))?;

    if let Some(cfg) = config {
        // Insert any custom authored sets in topological parent order.
        let mut pending: Vec<(&String, &AbstractSetSpec)> = cfg.sets.iter().collect();
        pending.sort_by_key(|(k, _)| k.as_str());
        while !pending.is_empty() {
            let before = pending.len();
            let mut next_pending = Vec::with_capacity(pending.len());
            for (name, spec) in pending {
                if sets.has_set_name(name) {
                    continue;
                }
                let parent = match &spec.parent {
                    Some(p) => match sets.find_set_guid(p) {
                        Some(g) => Some(g),
                        None => {
                            next_pending.push((name, spec));
                            continue;
                        }
                    },
                    None => Some(full),
                };
                sets.add_set(name.as_str(), parent)?;
            }
            pending = next_pending;
            ensure!(
                pending.len() < before,
                "invalid or cyclic parent in abstract-skeleton.json sets"
            );
        }
    }
    let set_collection = Arc::new(sets);

    let mut label_binding = AbstractSkeletonLabelBinding::new(vec![label_collection.clone()]);
    for bone in bone_names {
        label_binding.bind_label(bone, bone.as_str())?;
    }
    auto_bind_standard_labels(bone_names, &mut label_binding)?;
    if let Some(cfg) = config {
        for (label, concrete) in &cfg.labels {
            ensure!(
                bone_names.iter().any(|b| b == concrete),
                "abstract-skeleton label '{label}' references unknown bone '{concrete}'"
            );
            label_binding.bind_label(label, concrete.as_str())?;
        }
    }

    let mut set_binding = AbstractSkeletonSetBinding::new(set_collection.clone());
    for bone in bone_names {
        let (set_name, retarget) = classify_bone_set(bone);
        set_binding.bind_bone(set_name, bone.as_str(), retarget)?;
    }
    if let Some(cfg) = config {
        for (set_name, spec) in &cfg.sets {
            for bone in &spec.bones {
                ensure!(
                    bone_names.iter().any(|b| b == bone),
                    "abstract-skeleton set '{set_name}' references unknown bone '{bone}'"
                );
                set_binding.bind_bone(set_name, bone.as_str(), spec.retarget)?;
            }
        }
    }

    Ok(DefaultAbstractSkeleton {
        label_collection,
        set_collection,
        label_binding: Arc::new(label_binding),
        set_binding: Arc::new(set_binding),
    })
}

fn side_matches(lower: &str, side: char) -> bool {
    if side == 'l' {
        lower.contains("left") || lower.ends_with("_l") || lower.starts_with("l_")
    } else {
        lower.contains("right") || lower.ends_with("_r") || lower.starts_with("r_")
    }
}

fn find_semantic_bone<'a>(
    bones: &'a [String],
    needles: &[&str],
    side: Option<char>,
    exclude: Option<&str>,
) -> Option<&'a str> {
    bones
        .iter()
        .find(|b| {
            if exclude == Some(b.as_str()) {
                return false;
            }
            let lower = b.to_ascii_lowercase();
            let side_ok = side.is_none_or(|s| side_matches(&lower, s));
            side_ok && needles.iter().any(|k| lower.contains(k))
        })
        .map(String::as_str)
}

fn auto_bind_standard_labels(
    bones: &[String],
    binding: &mut AbstractSkeletonLabelBinding,
) -> Result<()> {
    let mut bind_opt = |label: &str, bone: Option<&str>| -> Result<()> {
        if let Some(b) = bone {
            binding.bind_label(label, b)?;
        }
        Ok(())
    };
    bind_opt("Root", find_semantic_bone(bones, &["root"], None, None))?;
    bind_opt(
        "Pelvis",
        find_semantic_bone(bones, &["pelvis", "hips", "hip"], None, None),
    )?;
    bind_opt("Spine", find_semantic_bone(bones, &["spine"], None, None))?;
    bind_opt(
        "Chest",
        find_semantic_bone(bones, &["chest", "spine2", "spine_02"], None, None),
    )?;
    bind_opt("Neck", find_semantic_bone(bones, &["neck"], None, None))?;
    bind_opt("Head", find_semantic_bone(bones, &["head"], None, None))?;

    for (side, prefix) in [('l', "Left"), ('r', "Right")] {
        let calf = find_semantic_bone(
            bones,
            &["knee", "shin", "calf", "lowerleg"],
            Some(side),
            None,
        );
        let thigh = find_semantic_bone(bones, &["thigh", "upleg", "upperleg"], Some(side), calf)
            .or_else(|| find_semantic_bone(bones, &["leg"], Some(side), calf));
        let calf = calf.or_else(|| find_semantic_bone(bones, &["leg"], Some(side), thigh));
        let foot = find_semantic_bone(bones, &["ankle", "foot"], Some(side), None);
        bind_opt(&format!("{prefix}Thigh"), thigh)?;
        bind_opt(&format!("{prefix}Calf"), calf)?;
        bind_opt(&format!("{prefix}Foot"), foot)?;

        let lower_arm =
            find_semantic_bone(bones, &["forearm", "lowerarm", "elbow"], Some(side), None);
        let upper_arm = find_semantic_bone(
            bones,
            &["upperarm", "shoulder", "clavicle"],
            Some(side),
            lower_arm,
        )
        .or_else(|| find_semantic_bone(bones, &["arm"], Some(side), lower_arm));
        let hand = find_semantic_bone(bones, &["wrist", "hand", "palm"], Some(side), None);
        bind_opt(&format!("{prefix}UpperArm"), upper_arm)?;
        bind_opt(&format!("{prefix}LowerArm"), lower_arm)?;
        bind_opt(&format!("{prefix}Hand"), hand)?;
    }
    Ok(())
}

fn classify_bone_set(bone: &str) -> (&'static str, TranslationRetargetMode) {
    let lower = bone.to_ascii_lowercase();
    if lower.contains("root") {
        return ("FullBody", TranslationRetargetMode::Animation);
    }
    if lower.contains("pelvis") || lower.contains("hips") || lower.contains("hip") {
        return ("LowerBody", TranslationRetargetMode::AnimationScaled);
    }
    if lower.contains("head") || lower.contains("neck") {
        return ("Head", TranslationRetargetMode::Skeleton);
    }
    if lower.contains("spine") || lower.contains("chest") {
        return ("Spine", TranslationRetargetMode::Skeleton);
    }
    let is_arm = [
        "shoulder", "clavicle", "arm", "elbow", "wrist", "hand", "finger",
    ]
    .iter()
    .any(|k| lower.contains(k));
    if is_arm {
        if side_matches(&lower, 'l') {
            return ("LeftArm", TranslationRetargetMode::Skeleton);
        }
        if side_matches(&lower, 'r') {
            return ("RightArm", TranslationRetargetMode::Skeleton);
        }
        return ("UpperBody", TranslationRetargetMode::Skeleton);
    }
    let is_leg = [
        "thigh", "leg", "knee", "calf", "shin", "ankle", "foot", "toe",
    ]
    .iter()
    .any(|k| lower.contains(k));
    if is_leg {
        if side_matches(&lower, 'l') {
            return ("LeftLeg", TranslationRetargetMode::Skeleton);
        }
        if side_matches(&lower, 'r') {
            return ("RightLeg", TranslationRetargetMode::Skeleton);
        }
        return ("LowerBody", TranslationRetargetMode::Skeleton);
    }
    ("FullBody", TranslationRetargetMode::Skeleton)
}
