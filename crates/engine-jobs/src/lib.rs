//! Lightweight game-engine DAG Job System backed by `crossbeam-deque` (Chase-Lev
//! work-stealing), `parking_lot` (low-latency wake/park), and `core_affinity` (P/E-core pinning),
//! alongside bounded priority `IoPool` and lock-free `TripleBuffer` handoff primitives.

pub mod dag;
pub mod io;
pub mod pool;
pub mod streamer;
pub mod triple_buffer;

pub use dag::{JobDep, JobHandle, JobNodeId, ScopedJobGraph};
pub use pool::{
    CoreAffinityPolicy, JobPriority, JobScope, PoolConfig, PoolStats, TaskContext, WorkerPool,
};
pub use streamer::{PageStreamer, PageStreamerConfig, PageStreamerStats, ReadyPage};
pub use triple_buffer::{TripleBuffer, TripleReader, TripleWriter};
