//! UE6 UAF Abstract Skeleton, Baked Attribute Schema, Value Spaces, and Skeleton-Agnostic Blend Masks.
//!
//! Mirrors `Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Public/UAF/AbstractSkeleton/*`,
//! `Attributes/*`, `BlendMask/*`, `BlendProfile/*`, and `ValueRuntime/Transformers/BoneSpace.h`.

mod bindings;
mod blend;
mod collections;
mod schema;
mod space;
#[cfg(test)]
mod tests;

pub(crate) use bindings::resolve_bone_or_label;
pub use bindings::{
    AbstractSetSpec, AbstractSkeletonConfig, AbstractSkeletonLabelBinding,
    AbstractSkeletonSetBinding, AttributeSetBinding, BoneSetBinding, ConcreteLabelBinding,
    DefaultAbstractSkeleton, STANDARD_BONE_LABELS, TranslationRetargetMode,
    create_default_bindings,
};
pub use blend::{AbstractBlendMask, BlendProfileType, NamedSetWeight, WeightValueBundle};
pub use collections::{
    AbstractLabel, AbstractSet, AbstractSkeletonLabelCollection, AbstractSkeletonSetCollection,
    AttributeType, LabelGuid, SetGuid,
};
pub use schema::{
    AttributeBindingIndex, AttributeSchema, AttributeSetIndex, NamedSetSchema, TypedSetSchema,
};
pub use space::{BlendRotationSpace, BoneSpace};
