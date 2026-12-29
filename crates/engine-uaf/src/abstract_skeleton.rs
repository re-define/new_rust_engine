//! UE6 UAF Abstract Skeleton, Baked Attribute Schema, Value Spaces, and Skeleton-Agnostic Blend Masks.
//!
//! Mirrors `Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Public/UAF/AbstractSkeleton/*`,
//! `Attributes/*`, `BlendMask/*`, `BlendProfile/*`, and `ValueRuntime/Transformers/BoneSpace.h`.

mod bindings;
mod blend;
mod collections;
mod defaults;
mod schema;
mod space;
#[cfg(test)]
mod tests;

pub(crate) use bindings::resolve_bone_or_label;
pub use bindings::{
    AbstractSkeletonLabelBinding, AbstractSkeletonSetBinding, AttributeSetBinding, BoneSetBinding,
    ConcreteLabelBinding, TranslationRetargetMode,
};
pub use blend::{AbstractBlendMask, BlendProfileType, NamedSetWeight, WeightValueBundle};
pub use collections::{
    AbstractLabel, AbstractSet, AbstractSkeletonLabelCollection, AbstractSkeletonSetCollection,
    AttributeType, LabelGuid, SetGuid,
};
pub use defaults::{
    AbstractSetSpec, AbstractSkeletonConfig, DefaultAbstractSkeleton, STANDARD_BONE_LABELS,
    create_default_bindings,
};
pub use schema::{
    AttributeBindingIndex, AttributeSchema, AttributeSetIndex, NamedSetSchema, TypedSetSchema,
};
pub use space::{BlendRotationSpace, BoneSpace};
