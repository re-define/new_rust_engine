//! Work-stealing multi-core job system, per-frame DAG `TaskGraph`,
//! and lock-free `TripleBuffer` handoff primitives for the GT / RT / RHI pipeline.

pub mod graph;
pub mod pool;
pub mod triple_buffer;

pub use graph::{TaskGraph, TaskHandle, TaskPriority};
pub use pool::{TaskContext, WorkerPool};
pub use triple_buffer::{TripleBuffer, TripleReader, TripleWriter};
