//! Physics simulation subsystem built on `rapier3d` behind a clean `PhysicsBackend` trait.
//! Operates on a dedicated physics-friendly proxy representation synchronized ONLY for
//! entities carrying `PHYSICS_CAPABLE | PHYSICS_ACTIVE` (near spatial chunks), stepping
//! asynchronously on a dedicated thread via double-buffered Input/Output snapshots.

pub mod backend;
pub mod rapier_backend;
pub mod thread;

pub use backend::{
    BodyKind, ContactEvent, JointDrive, JointLink, PhysicsBackend, PhysicsBodySpawn,
    PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery, SimulationClock, SweepHit,
    TriggerEvent,
};
pub use rapier_backend::{RapierBackend, RapierQuerySnapshot};
pub use thread::PhysicsThread;
