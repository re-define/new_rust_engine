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
use std::collections::HashMap;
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

    /// Compile a batch of compute shaders in parallel across `workers` in declaration order.
    pub fn compile_compute_batch(
        &self,
        workers: &WorkerPool,
        programs: &[(&'static str, &[u8])],
    ) -> Result<Vec<PipelineHandle>> {
        if programs.is_empty() {
            return Ok(Vec::new());
        }
        let mut order: Vec<_> = (0..programs.len()).collect();
        order.sort_unstable_by_key(|&i| std::cmp::Reverse(programs[i].1.len()));
        let (first, pending) = order.split_at(workers.total_slots().min(order.len()));
        let next = AtomicUsize::new(0);
        let groups = workers.try_map_chunks_with_priority(
            engine_jobs::JobPriority::Normal,
            first,
            |initial, _| -> Result<_> {
                let mut pool = self.make_pool(None);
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
        let mut pipelines = vec![PipelineHandle::null(); programs.len()];
        let mut guard = self.owners.lock().unwrap();
        for (pool, handles) in groups {
            for (i, handle) in handles {
                pipelines[i] = handle;
            }
            guard.push(pool);
        }
        Ok(pipelines)
    }

    /// Compile a single compute shader synchronously.
    pub fn compile_compute(&self, name: &'static str, code: &[u8]) -> Result<PipelineHandle> {
        let mut pool = self.make_pool(Some(name));
        let _span = self.device.trace.startup().span("ComputePipeline", name);
        let handle = pool.compute(code).with_context(|| name)?;
        let _ = pool.save_cache();
        self.owners.lock().unwrap().push(pool);
        Ok(handle)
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
        let _ = pool.save_cache();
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

struct FeatureEntry {
    value: Arc<dyn Any + Send + Sync>,
    extent_dependent: bool,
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
        self.get_or_init_inner(false, init)
    }

    /// Get or lazily initialize an extent-dependent feature resource.
    /// Automatically retired through `DeferredDeletionQueue` on viewport resize.
    pub fn get_or_init_extent<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> Result<T>,
    ) -> Result<Arc<T>> {
        self.get_or_init_inner(true, init)
    }

    fn get_or_init_inner<T: Send + Sync + 'static>(
        &self,
        extent_dependent: bool,
        init: impl FnOnce() -> Result<T>,
    ) -> Result<Arc<T>> {
        let key = TypeId::of::<T>();
        if let Some(existing) = self.entries.lock().unwrap().get(&key) {
            return Ok(Arc::clone(&existing.value)
                .downcast::<T>()
                .expect("FeatureStorage type invariant"));
        }
        // Construct outside the lock so nested feature lookups or parallel compilations never deadlock.
        let created = Arc::new(init()?);
        let mut map = self.entries.lock().unwrap();
        let entry = map.entry(key).or_insert_with(|| FeatureEntry {
            value: Arc::clone(&created) as Arc<dyn Any + Send + Sync>,
            extent_dependent,
        });
        Ok(Arc::clone(&entry.value)
            .downcast::<T>()
            .expect("FeatureStorage type invariant"))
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
        let retired: Vec<Arc<dyn Any + Send + Sync>> = {
            let mut map = self.entries.lock().unwrap();
            let keys: Vec<TypeId> = map
                .iter()
                .filter_map(|(&k, v)| v.extent_dependent.then_some(k))
                .collect();
            keys.into_iter()
                .filter_map(|k| map.remove(&k).map(|e| e.value))
                .collect()
        };
        if !retired.is_empty() {
            deletions.push(retire_timeline, retired);
        }
    }

    /// Retire every feature entry (pipelines and feature state) via `DeferredDeletionQueue`
    /// so render features re-initialize cleanly on shader hot-reload.
    pub fn retire_all(&self, deletions: &DeferredDeletionQueue, retire_timeline: u64) {
        let retired: Vec<Arc<dyn Any + Send + Sync>> = {
            let mut map = self.entries.lock().unwrap();
            map.drain().map(|(_, entry)| entry.value).collect()
        };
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
