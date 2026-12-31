//! Decentralized pipeline compilation registry & typed per-feature GPU resource storage.
//!
//! Eliminates the monolithic `RenderPipelines` struct and central target/buffer ownership:
//! - Each `render-*` crate compiles and owns its own pipelines via `PipelineRegistry`
//!   (backed by a persistent `VkPipelineCache` and parallel `WorkerPool` compilation).
//! - Each `render-*` crate lazily allocates and owns its persistent / extent-dependent
//!   GPU buffers, images, and bindless slots inside `FeatureStorage`.

use anyhow::{Context, Result};
use engine_jobs::WorkerPool;
use engine_rhi::{PipelineHandle, PipelineLayoutHandle};
use engine_rhi_vulkan::{DeferredDeletionQueue, VulkanDevice, pipelines::PipelinePool};
use std::any::{Any, TypeId};
use std::collections::{HashMap, hash_map::Entry};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

/// Decentralized pipeline compiler owned by `GpuSceneCache`.
///
/// Any `render-*` crate or plugin compiles its own compute / graphics pipelines on demand
/// and receives opaque `PipelineHandle`s whose lifetimes are managed by this registry.
pub struct PipelineRegistry {
    device: Arc<VulkanDevice>,
    layout: PipelineLayoutHandle,
    cache_dir: Option<PathBuf>,
    owners: Mutex<Vec<PipelinePool>>,
}

impl PipelineRegistry {
    pub fn new(
        device: Arc<VulkanDevice>,
        layout: PipelineLayoutHandle,
        cache_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            device,
            layout,
            cache_dir,
            owners: Mutex::new(Vec::new()),
        }
    }

    fn make_pool(&self, cache_name: Option<&str>) -> PipelinePool {
        if let (Some(dir), Some(name)) = (&self.cache_dir, cache_name) {
            PipelinePool::with_cache_path(
                Arc::clone(&self.device),
                self.layout,
                dir.join(format!("{name}.vkcache")),
            )
        } else {
            PipelinePool::new(Arc::clone(&self.device), self.layout)
        }
    }

    /// Compile a batch of compute shaders in parallel across `workers` in declaration order,
    /// seeded from a persistent on-disk `VkPipelineCache` and merged back after compilation.
    pub fn compile_compute_batch(
        &self,
        workers: &WorkerPool,
        programs: &[(&'static str, &[u8])],
    ) -> Result<Vec<PipelineHandle>> {
        if programs.is_empty() {
            return Ok(Vec::new());
        }
        // Derive a deterministic cache file from the batch's shader names & SPIR-V sizes so
        // every compute pipeline bundle benefits from warm `VkPipelineCache` across restarts.
        let (cache_path, initial_bytes) = if let Some(dir) = &self.cache_dir {
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for &(name, code) in programs {
                for &b in name.as_bytes() {
                    h ^= u64::from(b);
                    h = h.wrapping_mul(0x0000_0100_0000_01b3);
                }
                h ^= code.len() as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            let path = dir.join(format!("compute_{h:016x}.vkcache"));
            let bytes = std::fs::read(&path).unwrap_or_default();
            (Some(path), bytes)
        } else {
            (None, Vec::new())
        };

        let mut order: Vec<_> = (0..programs.len()).collect();
        order.sort_unstable_by_key(|&i| std::cmp::Reverse(programs[i].1.len()));
        let (first, pending) = order.split_at(workers.total_slots().min(order.len()));
        let next = AtomicUsize::new(0);
        let init_slice: &[u8] = &initial_bytes;
        let mut groups = workers.try_map_chunks_with_priority(
            engine_jobs::JobPriority::Normal,
            first,
            |initial, _| -> Result<_> {
                let mut pool = PipelinePool::with_initial_cache(
                    Arc::clone(&self.device),
                    self.layout,
                    None,
                    init_slice,
                );
                let mut handles = Vec::new();
                let more = std::iter::from_fn(|| pending.get(next.fetch_add(1, Ordering::Relaxed)));
                for &i in initial.iter().chain(more) {
                    let (name, code) = programs[i];
                    let _span = self.device.trace.startup().span("ComputePipeline", name);
                    let handle = pool.compute(code).with_context(|| name)?;
                    handles.push((i, handle));
                }
                Ok((pool, handles))
            },
        )?;
        if let Some(path) = cache_path
            && !groups.is_empty()
        {
            let mut merged = PipelinePool::with_initial_cache(
                Arc::clone(&self.device),
                self.layout,
                Some(path),
                &initial_bytes,
            );
            let refs: Vec<&PipelinePool> = groups.iter().map(|(p, _)| p).collect();
            if let Err(err) = merged.merge_caches(&refs) {
                eprintln!("[PipelineRegistry] failed to merge worker caches: {err:#}");
            }
            // `PipelinePool::drop` persists the merged cache to disk once on scope exit.
        }
        let mut pipelines = vec![PipelineHandle::null(); programs.len()];
        let mut guard = self.owners.lock().unwrap();
        for (pool, handles) in groups.drain(..) {
            for (i, handle) in handles {
                pipelines[i] = handle;
            }
            guard.push(pool);
        }
        Ok(pipelines)
    }

    /// Compile a batch of graphics/raster pipelines inside one shared backend-agnostic
    /// [`engine_rhi::RhiPipelineBuilder`] backed by a named persistent pipeline cache.
    pub fn compile_graphics_batch<T>(
        &self,
        cache_name: &str,
        build: impl FnOnce(&mut dyn engine_rhi::RhiPipelineBuilder) -> Result<T>,
    ) -> Result<T> {
        let mut pool = self.make_pool(Some(cache_name));
        let result = build(&mut pool)?;
        if let Err(err) = pool.save_cache() {
            eprintln!("[PipelineRegistry] failed to save graphics cache '{cache_name}': {err:#}");
        }
        self.owners.lock().unwrap().push(pool);
        Ok(result)
    }

    /// Retire all owned pipeline pools through `DeferredDeletionQueue` so features
    /// can cleanly recompile pipelines on hot-reload without racing GPU execution.
    pub fn retire_all(&self, deletions: &DeferredDeletionQueue, retire_timeline: u64) {
        let retired: Vec<PipelinePool> = std::mem::take(&mut *self.owners.lock().unwrap());
        if !retired.is_empty() {
            deletions.push(retire_timeline, retired);
        }
    }
}

type RetireHook = Box<dyn FnOnce(u64) + Send + Sync>;

struct FeatureEntry {
    value: Arc<dyn Any + Send + Sync>,
    extent_dependent: bool,
    on_retire: Option<RetireHook>,
}

/// Thread-safe typed resource container (`TypeMap`) owned by `GpuSceneCache`.
///
/// Features store their own pipeline bundles, persistent buffers/LUTs, and
/// resolution-dependent targets here without modifying `engine-render-core`.
#[derive(Default)]
pub struct FeatureStorage {
    entries: Mutex<HashMap<TypeId, FeatureEntry>>,
}

impl FeatureStorage {
    /// Get or lazily initialize a persistent feature resource (survives viewport resize).
    pub fn get_or_init<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> Result<T>,
    ) -> Result<Arc<T>> {
        self.get_or_init_inner(false, init, None::<fn(&T, u64)>)
    }

    /// Get or lazily initialize a persistent feature resource with a timeline-aware retire hook
    /// invoked immediately before the resource is pushed onto `DeferredDeletionQueue` (e.g. bindless slots).
    /// If another initializer won the race, the unpublished candidate is retired at timeline zero.
    pub fn get_or_init_with_retire<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> Result<T>,
        on_retire: impl FnOnce(&T, u64) + Send + Sync + 'static,
    ) -> Result<Arc<T>> {
        self.get_or_init_inner(false, init, Some(on_retire))
    }

    /// Get or lazily initialize an extent-dependent feature resource.
    /// Automatically retired through `DeferredDeletionQueue` on viewport resize.
    pub fn get_or_init_extent<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> Result<T>,
    ) -> Result<Arc<T>> {
        self.get_or_init_inner(true, init, None::<fn(&T, u64)>)
    }

    fn get_or_init_inner<T: Send + Sync + 'static>(
        &self,
        extent_dependent: bool,
        init: impl FnOnce() -> Result<T>,
        retire: Option<impl FnOnce(&T, u64) + Send + Sync + 'static>,
    ) -> Result<Arc<T>> {
        if let Some(existing) = self.get::<T>() {
            return Ok(existing);
        }
        // Compile outside the lock: initialization can look up another feature.
        let candidate = init()?;
        let mut map = self.entries.lock().unwrap();
        match map.entry(TypeId::of::<T>()) {
            Entry::Occupied(entry) => {
                let winner = Arc::clone(&entry.get().value);
                drop(map);
                // The candidate never reached a GPU packet. Release its slots
                // without waiting for another submission or locking out siblings.
                if let Some(cleanup) = retire {
                    cleanup(&candidate, 0);
                }
                Ok(winner
                    .downcast::<T>()
                    .expect("FeatureStorage type invariant"))
            }
            Entry::Vacant(entry) => {
                let created = Arc::new(candidate);
                let on_retire = retire.map(|cleanup| {
                    let value = Arc::clone(&created);
                    Box::new(move |timeline| cleanup(&value, timeline)) as RetireHook
                });
                entry.insert(FeatureEntry {
                    value: created.clone(),
                    extent_dependent,
                    on_retire,
                });
                Ok(created)
            }
        }
    }

    /// Look up an already-initialized feature resource without allocating it.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.entries
            .lock()
            .unwrap()
            .get(&TypeId::of::<T>())
            .map(|e| {
                Arc::clone(&e.value)
                    .downcast::<T>()
                    .expect("FeatureStorage type invariant")
            })
    }

    /// Retire all extent-dependent feature resources via the GPU timeline deletion queue on resize.
    pub fn retire_extent_dependent(&self, deletions: &DeferredDeletionQueue, retire_timeline: u64) {
        let entries: Vec<FeatureEntry> = {
            let mut map = self.entries.lock().unwrap();
            let keys: Vec<TypeId> = map
                .iter()
                .filter_map(|(&k, v)| v.extent_dependent.then_some(k))
                .collect();
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        };
        Self::retire_entries(entries, deletions, retire_timeline);
    }

    /// Retire every feature entry (pipelines and feature state) via `DeferredDeletionQueue`
    /// so render features re-initialize cleanly on shader hot-reload.
    pub fn retire_all(&self, deletions: &DeferredDeletionQueue, retire_timeline: u64) {
        let entries: Vec<FeatureEntry> = {
            let mut map = self.entries.lock().unwrap();
            map.drain().map(|(_, entry)| entry).collect()
        };
        Self::retire_entries(entries, deletions, retire_timeline);
    }

    fn retire_entries(
        entries: Vec<FeatureEntry>,
        deletions: &DeferredDeletionQueue,
        retire_timeline: u64,
    ) {
        let mut retired = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(hook) = entry.on_retire {
                hook(retire_timeline);
            }
            retired.push(entry.value);
        }
        if !retired.is_empty() {
            deletions.push(retire_timeline, retired);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[test]
    fn racing_feature_initializers_retire_only_the_unpublished_candidate_immediately() -> Result<()>
    {
        let storage = Arc::new(FeatureStorage::default());
        let gate = std::sync::Barrier::new(2);
        let retired = Arc::new(Mutex::new(Vec::new()));
        let build = |value: u32| {
            let records = Arc::clone(&retired);
            let owner = Arc::downgrade(&storage);
            storage.get_or_init_with_retire(
                || {
                    gate.wait();
                    Ok(value)
                },
                move |candidate, timeline| {
                    // A hook may look up another feature. Never invoke it under the map lock.
                    assert!(owner.upgrade().unwrap().entries.try_lock().is_ok());
                    records.lock().unwrap().push((*candidate, timeline));
                },
            )
        };
        let (first, second) = std::thread::scope(|scope| {
            let other = scope.spawn(|| build(2));
            (build(1), other.join().unwrap())
        });
        let winner = first?;
        assert!(Arc::ptr_eq(&winner, &second?));
        let loser = 3 - *winner;
        assert_eq!(*retired.lock().unwrap(), [(loser, 0)]);
        let deletions = DeferredDeletionQueue::default();
        storage.retire_all(&deletions, 11);
        assert_eq!(*retired.lock().unwrap(), [(loser, 0), (*winner, 11)]);
        assert_eq!(deletions.collect(10), 0);
        assert_eq!(deletions.collect(11), 1);
        Ok(())
    }

    #[test]
    fn feature_storage_persists_and_retires_extent_dependent_entries() -> Result<()> {
        let storage = FeatureStorage::default();
        let persisted = storage.get_or_init(|| Ok(42u32))?;
        assert_eq!(*persisted, 42);

        let dropped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&dropped);
        let _ = storage.get_or_init_extent(move || Ok(DropFlag(flag)))?;
        assert!(!dropped.load(Ordering::Acquire));

        let deletions = DeferredDeletionQueue::default();
        storage.retire_extent_dependent(&deletions, 10);
        // Persistent entry remains; extent-dependent entry removed and held until timeline 10.
        assert_eq!(storage.get::<u32>().as_deref(), Some(&42));
        assert!(storage.get::<DropFlag>().is_none());
        assert!(!dropped.load(Ordering::Acquire));

        deletions.collect(10);
        assert!(dropped.load(Ordering::Acquire));

        // Full pipeline/feature reload retires persistent entries safely behind the timeline.
        storage.retire_all(&deletions, 20);
        assert!(storage.get::<u32>().is_none());
        deletions.collect(20);
        Ok(())
    }
}
