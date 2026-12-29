//! Authoring config (`abstract-skeleton.json`) and default semantic humanoid binding generator
//! (`UE::UAF::AbstractSkeleton::FUtils::GetOrCreateDefaultBindings`).

use super::bindings::{
    AbstractSkeletonLabelBinding, AbstractSkeletonSetBinding, TranslationRetargetMode,
};
use super::collections::{
    AbstractSkeletonLabelCollection, AbstractSkeletonSetCollection, AttributeType,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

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

fn build_default_labels(
    bone_names: &[String],
    config: Option<&AbstractSkeletonConfig>,
) -> Result<Arc<AbstractSkeletonLabelCollection>> {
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
    Ok(Arc::new(labels))
}

fn build_default_sets(
    config: Option<&AbstractSkeletonConfig>,
) -> Result<Arc<AbstractSkeletonSetCollection>> {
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
    Ok(Arc::new(sets))
}

/// Mirrors `UE::UAF::AbstractSkeleton::FUtils::GetOrCreateDefaultBindings`:
/// generates canonical semantic label & set collections (`FullBody`, `LowerBody`, `UpperBody`,
/// `Spine`, `Head`, `LeftArm`, `RightArm`, `LeftLeg`, `RightLeg`) and binds any concrete skeleton
/// (Kimodo-SOMA, Mixamo, UE Mannequin, Pico, or custom), with optional JSON overrides.
pub fn create_default_bindings(
    bone_names: &[String],
    config: Option<&AbstractSkeletonConfig>,
) -> Result<DefaultAbstractSkeleton> {
    let label_collection = build_default_labels(bone_names, config)?;
    let set_collection = build_default_sets(config)?;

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
