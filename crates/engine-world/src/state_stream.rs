//! Lock-free-friendly Copy-on-Write `StateStream` GT -> RT publication pipeline,
//! inspired by UE 5.10 / UE 6.0 `StateStream`:
//! - `Pow2ChunkedStorage<T>`: geometric power-of-two bucket storage where existing buckets
//!   never reallocate or move in memory.
//! - Generational `StateHandle` for safe create/update/destroy across ticks.
//! - Immutable `Arc<TickSnapshot<S>>` published on `end_tick()` carrying sparse deltas +
//!   simulation timestamp `sim_time_s`.
//! - Decoupled `StateStreamConsumer<S>` (RT side) pulling snapshots without blocking GT,
//!   interpolating arbitrary `render_time_s` smoothly via `Interpolatable::interpolate(a, b, alpha)`,
//!   and advancing an atomic `rt_consumed_tick` watermark so GT's non-blocking GC reclaims
//!   superseded snapshots automatically.

use glam::{DVec3, Quat, Vec3};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

const INITIAL_BUCKET_CAP: usize = 64;

/// Stable generational handle into `Pow2ChunkedStorage` / `StateStream`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StateHandle {
    pub index: u32,
    pub generation: u32,
}

impl StateHandle {
    pub const INVALID: Self = Self {
        index: u32::MAX,
        generation: 0,
    };

    #[inline]
    pub fn is_valid(self) -> bool {
        self.generation != 0 && self.index != u32::MAX
    }
}

/// Geometric power-of-two chunked storage (`64, 64, 128, 256, 512, ...`).
/// Appending new buckets never reallocates or moves previously allocated buckets.
pub struct Pow2ChunkedStorage<T> {
    buckets: Vec<Vec<Option<T>>>,
    generations: Vec<u32>,
    free_list: Vec<u32>,
    len: usize,
}

impl<T> Default for Pow2ChunkedStorage<T> {
    fn default() -> Self {
        Self {
            buckets: Vec::new(),
            generations: Vec::new(),
            free_list: Vec::new(),
            len: 0,
        }
    }
}

impl<T> Pow2ChunkedStorage<T> {
    #[inline]
    fn locate(index: usize) -> (usize, usize) {
        if index < INITIAL_BUCKET_CAP {
            (0, index)
        } else {
            let shifted = index / INITIAL_BUCKET_CAP;
            let bucket = (usize::BITS - shifted.leading_zeros()) as usize;
            let bucket_start = INITIAL_BUCKET_CAP << (bucket - 1);
            (bucket, index - bucket_start)
        }
    }

    #[inline]
    fn bucket_capacity(bucket: usize) -> usize {
        if bucket == 0 {
            INITIAL_BUCKET_CAP
        } else {
            INITIAL_BUCKET_CAP << (bucket - 1)
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    pub fn insert(&mut self, value: T) -> StateHandle {
        let index = if let Some(free) = self.free_list.pop() {
            free as usize
        } else {
            let idx = self.generations.len();
            self.generations.push(1);
            idx
        };
        let (bucket_idx, offset) = Self::locate(index);
        while self.buckets.len() <= bucket_idx {
            let cap = Self::bucket_capacity(self.buckets.len());
            let mut b = Vec::with_capacity(cap);
            b.resize_with(cap, || None);
            self.buckets.push(b);
        }
        self.buckets[bucket_idx][offset] = Some(value);
        self.len += 1;
        StateHandle {
            index: index as u32,
            generation: self.generations[index],
        }
    }

    #[inline]
    pub fn get(&self, handle: StateHandle) -> Option<&T> {
        let idx = handle.index as usize;
        if *self.generations.get(idx)? != handle.generation {
            return None;
        }
        let (b, o) = Self::locate(idx);
        self.buckets.get(b)?.get(o)?.as_ref()
    }

    #[inline]
    pub fn get_mut(&mut self, handle: StateHandle) -> Option<&mut T> {
        let idx = handle.index as usize;
        if *self.generations.get(idx)? != handle.generation {
            return None;
        }
        let (b, o) = Self::locate(idx);
        self.buckets.get_mut(b)?.get_mut(o)?.as_mut()
    }

    pub fn remove(&mut self, handle: StateHandle) -> Option<T> {
        let idx = handle.index as usize;
        if *self.generations.get(idx)? != handle.generation {
            return None;
        }
        let (b, o) = Self::locate(idx);
        let removed = self.buckets.get_mut(b)?.get_mut(o)?.take()?;
        self.generations[idx] = self.generations[idx].wrapping_add(1).max(1);
        self.free_list.push(handle.index);
        self.len -= 1;
        Some(removed)
    }

    pub fn iter(&self) -> impl Iterator<Item = (StateHandle, &T)> {
        let generations = &self.generations;
        self.buckets.iter().enumerate().flat_map(move |(b, slots)| {
            let base = if b == 0 {
                0
            } else {
                INITIAL_BUCKET_CAP << (b - 1)
            };
            slots.iter().enumerate().filter_map(move |(o, slot)| {
                let value = slot.as_ref()?;
                let index = base + o;
                let generation = generations[index];
                Some((
                    StateHandle {
                        index: index as u32,
                        generation,
                    },
                    value,
                ))
            })
        })
    }
}

/// Trait for render-thread temporal interpolation between two published `StateStream` ticks.
pub trait Interpolatable: Clone {
    fn interpolate(a: &Self, b: &Self, alpha: f32) -> Self;
}

impl Interpolatable for f32 {
    #[inline]
    fn interpolate(a: &Self, b: &Self, alpha: f32) -> Self {
        a + (b - a) * alpha
    }
}

impl Interpolatable for f64 {
    #[inline]
    fn interpolate(a: &Self, b: &Self, alpha: f32) -> Self {
        a + (b - a) * f64::from(alpha)
    }
}

impl Interpolatable for Vec3 {
    #[inline]
    fn interpolate(a: &Self, b: &Self, alpha: f32) -> Self {
        a.lerp(*b, alpha)
    }
}

impl Interpolatable for DVec3 {
    #[inline]
    fn interpolate(a: &Self, b: &Self, alpha: f32) -> Self {
        a.lerp(*b, f64::from(alpha))
    }
}

impl Interpolatable for Quat {
    #[inline]
    fn interpolate(a: &Self, b: &Self, alpha: f32) -> Self {
        a.slerp(*b, alpha)
    }
}

/// Standard world-space transform payload ready for GT -> RT `StateStream` interpolation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformState {
    pub position: DVec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for TransformState {
    fn default() -> Self {
        Self {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        }
    }
}

impl Interpolatable for TransformState {
    #[inline]
    fn interpolate(a: &Self, b: &Self, alpha: f32) -> Self {
        Self {
            position: a.position.lerp(b.position, f64::from(alpha)),
            rotation: a.rotation.slerp(b.rotation, alpha),
            scale: a.scale.lerp(b.scale, alpha),
        }
    }
}

/// Immutable per-tick delta packet published from GT to RT (`Arc`-shared, zero-copy).
#[derive(Clone, Debug)]
pub struct TickSnapshot<S> {
    pub tick_id: u64,
    pub sim_time_s: f64,
    pub created: Vec<(StateHandle, S)>,
    pub updated: Vec<(StateHandle, S)>,
    pub destroyed: Vec<StateHandle>,
}

/// Game-thread CoW state publisher with non-blocking snapshot retirement GC.
pub struct StateStream<S: Interpolatable + Send + Sync + 'static> {
    live: Pow2ChunkedStorage<S>,
    in_progress: Option<TickSnapshot<S>>,
    next_tick_id: u64,
    published: Mutex<VecDeque<Arc<TickSnapshot<S>>>>,
    rt_consumed_tick: AtomicU64,
    max_retained_snapshots: usize,
}

impl<S: Interpolatable + Send + Sync + 'static> Default for StateStream<S> {
    fn default() -> Self {
        Self::new(8)
    }
}

impl<S: Interpolatable + Send + Sync + 'static> StateStream<S> {
    pub fn new(max_retained_snapshots: usize) -> Self {
        Self {
            live: Pow2ChunkedStorage::default(),
            in_progress: None,
            next_tick_id: 1,
            published: Mutex::new(VecDeque::new()),
            rt_consumed_tick: AtomicU64::new(0),
            max_retained_snapshots: max_retained_snapshots.max(2),
        }
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        self.live.len()
    }

    pub fn retained_snapshots(&self) -> usize {
        self.published.lock().unwrap().len()
    }

    pub fn get(&self, handle: StateHandle) -> Option<&S> {
        self.live.get(handle)
    }

    /// Open a new simulation tick delta batch at timestamp `sim_time_s`.
    pub fn begin_tick(&mut self, sim_time_s: f64) {
        assert!(
            self.in_progress.is_none(),
            "StateStream::begin_tick called before previous end_tick"
        );
        let tick_id = self.next_tick_id;
        self.next_tick_id += 1;
        self.in_progress = Some(TickSnapshot {
            tick_id,
            sim_time_s,
            created: Vec::new(),
            updated: Vec::new(),
            destroyed: Vec::new(),
        });
    }

    /// Allocate a new handle in geometric `Pow2ChunkedStorage` and stage its creation delta.
    pub fn create(&mut self, initial: S) -> StateHandle {
        let handle = self.live.insert(initial.clone());
        if let Some(batch) = &mut self.in_progress {
            batch.created.push((handle, initial));
        }
        handle
    }

    /// Update an existing handle's state and stage its CoW delta for the current tick.
    pub fn update(&mut self, handle: StateHandle, next: S) -> bool {
        let Some(slot) = self.live.get_mut(handle) else {
            return false;
        };
        *slot = next.clone();
        if let Some(batch) = &mut self.in_progress {
            batch.updated.push((handle, next));
        }
        true
    }

    /// Destroy a handle and stage its retirement delta.
    pub fn destroy(&mut self, handle: StateHandle) -> bool {
        if self.live.remove(handle).is_none() {
            return false;
        }
        if let Some(batch) = &mut self.in_progress {
            batch.destroyed.push(handle);
        }
        true
    }

    /// Seal the tick's immutable `Arc<TickSnapshot<S>>`, publish to RT, and run non-blocking GC
    /// retiring ticks strictly superseded by `rt_consumed_tick`.
    pub fn end_tick(&mut self) -> u64 {
        let batch = self
            .in_progress
            .take()
            .expect("StateStream::end_tick called without begin_tick");
        let tick_id = batch.tick_id;
        let consumed = self.rt_consumed_tick.load(Ordering::Acquire);
        let mut queue = self.published.lock().unwrap();
        queue.push_back(Arc::new(batch));
        // Non-blocking GC: reclaim ticks older than what RT has already absorbed (always keep >= 2 for bracketing).
        while queue.len() > 2 && queue.front().is_some_and(|s| s.tick_id <= consumed) {
            queue.pop_front();
        }
        while queue.len() > self.max_retained_snapshots {
            queue.pop_front();
        }
        tick_id
    }

    fn pull_since(&self, after_tick: u64, out: &mut Vec<Arc<TickSnapshot<S>>>) {
        out.clear();
        let queue = self.published.lock().unwrap();
        for snap in queue.iter() {
            if snap.tick_id > after_tick {
                out.push(snap.clone());
            }
        }
    }

    fn mark_consumed(&self, tick_id: u64) {
        self.rt_consumed_tick.fetch_max(tick_id, Ordering::Release);
    }
}

#[derive(Clone)]
struct KeyframedEntry<S> {
    prev_time_s: f64,
    prev: S,
    curr_time_s: f64,
    curr: S,
}

/// Render-thread consumer maintaining temporal `(prev, curr)` state per handle for smooth
/// continuous interpolation across simulation ticks without locking GT storage.
pub struct StateStreamConsumer<S: Interpolatable + Send + Sync + 'static> {
    entries: HashMap<StateHandle, KeyframedEntry<S>>,
    last_tick_id: u64,
    scratch: Vec<Arc<TickSnapshot<S>>>,
}

impl<S: Interpolatable + Send + Sync + 'static> Default for StateStreamConsumer<S> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            last_tick_id: 0,
            scratch: Vec::new(),
        }
    }
}

impl<S: Interpolatable + Send + Sync + 'static> StateStreamConsumer<S> {
    #[inline]
    pub fn live_count(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn last_tick_id(&self) -> u64 {
        self.last_tick_id
    }

    /// Pull newly published `Arc<TickSnapshot<S>>`s from `stream` and update the atomic GC watermark.
    pub fn sync(&mut self, stream: &StateStream<S>) -> usize {
        stream.pull_since(self.last_tick_id, &mut self.scratch);
        let pulled = self.scratch.len();
        for snap in &self.scratch {
            let t = snap.sim_time_s;
            for (h, val) in &snap.created {
                self.entries.insert(
                    *h,
                    KeyframedEntry {
                        prev_time_s: t,
                        prev: val.clone(),
                        curr_time_s: t,
                        curr: val.clone(),
                    },
                );
            }
            for (h, val) in &snap.updated {
                if let Some(entry) = self.entries.get_mut(h) {
                    entry.prev_time_s = entry.curr_time_s;
                    entry.prev = entry.curr.clone();
                    entry.curr_time_s = t;
                    entry.curr = val.clone();
                } else {
                    self.entries.insert(
                        *h,
                        KeyframedEntry {
                            prev_time_s: t,
                            prev: val.clone(),
                            curr_time_s: t,
                            curr: val.clone(),
                        },
                    );
                }
            }
            for h in &snap.destroyed {
                self.entries.remove(h);
            }
            self.last_tick_id = snap.tick_id;
        }
        if self.last_tick_id > 0 {
            stream.mark_consumed(self.last_tick_id);
        }
        pulled
    }

    /// Sample an interpolated state for `handle` at arbitrary display timestamp `render_time_s`.
    pub fn sample_interpolated(&self, render_time_s: f64, handle: StateHandle) -> Option<S> {
        let entry = self.entries.get(&handle)?;
        let span = entry.curr_time_s - entry.prev_time_s;
        if span <= 1e-9 {
            return Some(entry.curr.clone());
        }
        let alpha = ((render_time_s - entry.prev_time_s) / span).clamp(0.0, 1.0) as f32;
        Some(S::interpolate(&entry.prev, &entry.curr, alpha))
    }

    /// Visit all live handles with their temporally interpolated state at `render_time_s`.
    pub fn for_each_interpolated(&self, render_time_s: f64, mut visit: impl FnMut(StateHandle, S)) {
        for (&handle, entry) in &self.entries {
            let span = entry.curr_time_s - entry.prev_time_s;
            let state = if span <= 1e-9 {
                entry.curr.clone()
            } else {
                let alpha = ((render_time_s - entry.prev_time_s) / span).clamp(0.0, 1.0) as f32;
                S::interpolate(&entry.prev, &entry.curr, alpha)
            };
            visit(handle, state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pow2_chunked_storage_grows_geometrically_and_recycles_handles() {
        let mut storage = Pow2ChunkedStorage::<u32>::default();
        let mut handles = Vec::new();
        for i in 0..300u32 {
            handles.push(storage.insert(i));
        }
        assert_eq!(storage.len(), 300);
        // Capacities: 64 + 64 + 128 + 256 = 512 -> 4 buckets.
        assert_eq!(storage.bucket_count(), 4);
        for (i, &h) in handles.iter().enumerate() {
            assert_eq!(storage.get(h), Some(&(i as u32)));
        }
        assert_eq!(storage.remove(handles[10]), Some(10));
        assert_eq!(storage.get(handles[10]), None);
        let reused = storage.insert(999);
        assert_eq!(reused.index, handles[10].index);
        assert_ne!(reused.generation, handles[10].generation);
        assert_eq!(storage.get(handles[10]), None);
        assert_eq!(storage.get(reused), Some(&999));
    }

    #[test]
    fn state_stream_cow_publication_interpolates_and_reclaims_old_ticks() {
        let mut stream = StateStream::<TransformState>::new(8);
        let mut rt = StateStreamConsumer::<TransformState>::default();

        // Tick 1 at t = 0.0
        stream.begin_tick(0.0);
        let h = stream.create(TransformState {
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        });
        stream.end_tick();
        assert_eq!(rt.sync(&stream), 1);

        // Tick 2 at t = 1.0: move to X = 10, rotate +90 deg Y
        stream.begin_tick(1.0);
        assert!(stream.update(
            h,
            TransformState {
                position: DVec3::new(10.0, 0.0, 0.0),
                rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
                scale: Vec3::splat(3.0),
            }
        ));
        stream.end_tick();
        assert_eq!(rt.sync(&stream), 1);

        // Midpoint render_time_s = 0.5 interpolates smoothly to X = 5, scale = 2, rot = +45 deg Y!
        let mid = rt.sample_interpolated(0.5, h).unwrap();
        assert!((mid.position - DVec3::new(5.0, 0.0, 0.0)).length() < 1e-5);
        assert!((mid.scale - Vec3::splat(2.0)).length() < 1e-5);
        let expected_rot = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
        assert!(mid.rotation.dot(expected_rot).abs() > 0.9999);

        // Advance several ticks and verify non-blocking GC keeps retained snapshots tightly bounded!
        for step in 2..=10 {
            stream.begin_tick(step as f64);
            stream.update(
                h,
                TransformState {
                    position: DVec3::new(step as f64 * 10.0, 0.0, 0.0),
                    ..Default::default()
                },
            );
            stream.end_tick();
            rt.sync(&stream);
        }
        assert!(
            stream.retained_snapshots() <= 3,
            "GC must retire superseded snapshots (retained={})",
            stream.retained_snapshots()
        );

        // Destroy removes from both GT and RT consumer.
        stream.begin_tick(11.0);
        assert!(stream.destroy(h));
        stream.end_tick();
        rt.sync(&stream);
        assert_eq!(rt.live_count(), 0);
        assert!(rt.sample_interpolated(11.0, h).is_none());
    }
}
