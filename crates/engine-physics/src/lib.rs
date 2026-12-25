//! Synchronous collision queries and a separately scheduled rigid-body simulation.
pub mod activation;
pub mod backend;
mod geometry;
mod query;
pub mod rapier_backend;
pub mod thread;

pub use activation::PhysicsActivationConfig;
pub use backend::{
    BodyKind, ContactEvent, DynamicBodySample, JointDrive, JointLink, PhysicsBackend,
    PhysicsBodySpawn, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, PhysicsStamp,
    QueryFilter, StepImpulses, SubstepQuery, SweepHit, TriggerEvent,
};
pub use geometry::PhysicsShape;
pub use query::{QueryView, QueryWorld};
pub use rapier_backend::RapierBackend;
pub use thread::PhysicsThread;
