use engine_core::{AssetHandle, AssetId};
use parking_lot::RwLock;
use std::any::{Any, TypeId};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Provenance and summary metadata tracked for every named asset registered in [`AssetRegistry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRecord {
    pub id: AssetId,
    pub key: String,
    pub type_name: &'static str,
    pub source_path: Option<PathBuf>,
    /// Cached `.ndag` content hash captured before cold CPU geometry compaction.
    pub dag_hash: Option<u64>,
    /// Original vertex/triangle counts preserved across cold CPU geometry compaction.
    pub cached_vertices: u32,
    pub cached_triangles: u32,
}

/// Default ring capacity for per-type change journals.
pub const DEFAULT_JOURNAL_CAPACITY: usize = 16_384;

/// Any new asset category implements `Asset` and registers dynamically with `AssetRegistry`
/// without altering core `Entity` structures.
pub trait Asset: Send + Sync + 'static {
    const TYPE_NAME: &'static str;
}

trait ErasedStorage: Send + Sync {
    fn as_any(&self) -> &dyn Any;
}

struct TypedStorage<T: Asset> {
    items: RwLock<HashMap<AssetId, Arc<T>>>,
    revision: AtomicU64,
    journal: RwLock<VecDeque<AssetId>>,
    journal_capacity: usize,
}

impl<T: Asset> TypedStorage<T> {
    fn new(journal_capacity: usize) -> Self {
        Self {
            items: RwLock::new(HashMap::new()),
            revision: AtomicU64::new(0),
            journal: RwLock::new(VecDeque::new()),
            journal_capacity: journal_capacity.max(1),
        }
    }

    fn record_change(&self, id: AssetId) {
        let mut journal = self.journal.write();
        if journal.len() >= self.journal_capacity {
            journal.pop_front();
        }
        journal.push_back(id);
        self.revision.fetch_add(1, Ordering::Release);
    }

    fn poll_changes(&self, cursor: &mut AssetCursor) -> TypedAssetDelta {
        let current = self.revision.load(Ordering::Acquire);
        if current == cursor.revision {
            return TypedAssetDelta::Unchanged;
        }
        let journal = self.journal.read();
        let current = self.revision.load(Ordering::Acquire);
        let since = cursor.revision;
        cursor.revision = current;
        let Some(distance) = current
            .checked_sub(since)
            .filter(|&n| n <= journal.len() as u64)
        else {
            return TypedAssetDelta::Overflowed;
        };
        if distance == 0 {
            return TypedAssetDelta::Unchanged;
        }
        TypedAssetDelta::Changed(
            journal
                .range(journal.len() - distance as usize..)
                .copied()
                .collect(),
        )
    }
}

impl<T: Asset> ErasedStorage for TypedStorage<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Independent per-consumer revision cursor into a per-type `AssetRegistry` change journal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssetCursor {
    revision: u64,
}

impl AssetCursor {
    #[inline]
    pub const fn new() -> Self {
        Self { revision: 0 }
    }

    #[inline]
    pub const fn at(revision: u64) -> Self {
        Self { revision }
    }

    #[inline]
    pub const fn revision(self) -> u64 {
        self.revision
    }

    #[inline]
    pub fn reset(&mut self) {
        self.revision = 0;
    }
}

/// Result of polling an isolated per-type journal via [`AssetRegistry::poll_changes_of`].
/// Bulk-loading thousands of one asset type (e.g. meshes) never overflows cursors watching another type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedAssetDelta {
    /// No assets of type `T` changed since `cursor`.
    Unchanged,
    /// Exact ordered `AssetId`s of type `T` inserted or replaced since `cursor`.
    Changed(Vec<AssetId>),
    /// Per-type journal overflowed before `cursor` caught up; consumer must conservatively rebuild.
    Overflowed,
}

impl TypedAssetDelta {
    #[inline]
    pub fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    #[inline]
    pub fn is_overflowed(&self) -> bool {
        matches!(self, Self::Overflowed)
    }

    #[inline]
    pub fn has_changes(&self) -> bool {
        !self.is_unchanged()
    }

    #[inline]
    pub fn as_slice(&self) -> Option<&[AssetId]> {
        match self {
            Self::Unchanged => Some(&[]),
            Self::Changed(v) => Some(v.as_slice()),
            Self::Overflowed => None,
        }
    }
}

/// Open, thread-safe, type-erased Asset Registry backed by `parking_lot::RwLock` and
/// isolated per-type change journals.
/// Entities store only `AssetHandle<T>` / `AssetId`; payloads live here behind `Arc<T>`.
pub struct AssetRegistry {
    revision: AtomicU64,
    journal_capacity: usize,
    storages: RwLock<HashMap<TypeId, Box<dyn ErasedStorage>>>,
    records: RwLock<HashMap<(TypeId, AssetId), AssetRecord>>,
}

impl Default for AssetRegistry {
    fn default() -> Self {
        Self::create_inner(DEFAULT_JOURNAL_CAPACITY)
    }
}

impl AssetRegistry {
    fn create_inner(journal_capacity: usize) -> Self {
        Self {
            revision: AtomicU64::new(0),
            journal_capacity: journal_capacity.max(1),
            storages: RwLock::new(HashMap::new()),
            records: RwLock::new(HashMap::new()),
        }
    }

    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_journal_capacity(journal_capacity: usize) -> Arc<Self> {
        Arc::new(Self::create_inner(journal_capacity))
    }

    pub fn journal_capacity(&self) -> usize {
        self.journal_capacity
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Current monotonic change revision for asset type `T` only (`0` if never inserted).
    pub fn type_revision<T: Asset>(&self) -> u64 {
        let map = self.storages.read();
        let Some(storage) = map
            .get(&TypeId::of::<T>())
            .and_then(|s| s.as_any().downcast_ref::<TypedStorage<T>>())
        else {
            return 0;
        };
        storage.revision.load(Ordering::Acquire)
    }

    /// Capture an `AssetCursor` positioned at the current per-type revision for `T`.
    #[inline]
    pub fn cursor_now_of<T: Asset>(&self) -> AssetCursor {
        AssetCursor::at(self.type_revision::<T>())
    }

    /// Poll incremental insertions/replacements strictly for asset type `T`.
    /// Isolated from high-volume bursts of unrelated asset types.
    pub fn poll_changes_of<T: Asset>(&self, cursor: &mut AssetCursor) -> TypedAssetDelta {
        let map = self.storages.read();
        let Some(storage) = map
            .get(&TypeId::of::<T>())
            .and_then(|s| s.as_any().downcast_ref::<TypedStorage<T>>())
        else {
            return TypedAssetDelta::Unchanged;
        };
        storage.poll_changes(cursor)
    }

    fn register_asset_type<T: Asset>(&self) {
        let mut map = self.storages.write();
        let cap = self.journal_capacity;
        map.entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(TypedStorage::<T>::new(cap)));
    }

    fn ensure_storage<T: Asset>(&self) {
        if !self.storages.read().contains_key(&TypeId::of::<T>()) {
            self.register_asset_type::<T>();
        }
    }

    fn insert_named_inner<T: Asset>(
        &self,
        key: &str,
        source_path: Option<PathBuf>,
        asset: T,
    ) -> AssetHandle<T> {
        let id = AssetId::from_path(key);
        // Record fresh provenance BEFORE publishing into storage & change journal so concurrent
        // readers never observe a newly published asset with missing or stale metadata.
        self.records.write().insert(
            (TypeId::of::<T>(), id),
            AssetRecord {
                id,
                key: key.to_owned(),
                type_name: T::TYPE_NAME,
                source_path,
                dag_hash: None,
                cached_vertices: 0,
                cached_triangles: 0,
            },
        );
        self.insert_with_id(id, asset)
    }

    /// Insert or replace an asset under a stable key/path and return its typed `AssetHandle<T>`.
    pub fn insert_named<T: Asset>(&self, key: &str, asset: T) -> AssetHandle<T> {
        self.insert_named_inner(key, None, asset)
    }

    /// Insert or replace a named asset while recording its backing disk path (local or external).
    pub fn insert_named_from_path<T: Asset>(
        &self,
        key: &str,
        source_path: impl Into<PathBuf>,
        asset: T,
    ) -> AssetHandle<T> {
        self.insert_named_inner(key, Some(source_path.into()), asset)
    }

    /// Look up recorded provenance metadata for `(T, id)`.
    pub fn record<T: Asset>(&self, id: AssetId) -> Option<AssetRecord> {
        self.records.read().get(&(TypeId::of::<T>(), id)).cloned()
    }

    pub fn insert_with_id<T: Asset>(&self, id: AssetId, asset: T) -> AssetHandle<T> {
        self.ensure_storage::<T>();
        let map = self.storages.read();
        let storage = map
            .get(&TypeId::of::<T>())
            .unwrap()
            .as_any()
            .downcast_ref::<TypedStorage<T>>()
            .unwrap();
        storage.items.write().insert(id, Arc::new(asset));
        storage.record_change(id);
        self.revision.fetch_add(1, Ordering::Release);
        AssetHandle::new(id)
    }

    pub fn get<T: Asset>(&self, handle: AssetHandle<T>) -> Option<Arc<T>> {
        let map = self.storages.read();
        let storage = map
            .get(&TypeId::of::<T>())?
            .as_any()
            .downcast_ref::<TypedStorage<T>>()?;
        storage.items.read().get(&handle.id).cloned()
    }

    /// Replace an existing asset's backing `Arc<T>` in-place WITHOUT advancing the global or
    /// per-type change journals (used for cold CPU payload compaction after GPU upload).
    pub fn compact_in_place<T: Asset>(&self, id: AssetId, f: impl FnOnce(&T) -> Option<T>) -> bool {
        let map = self.storages.read();
        let Some(storage) = map
            .get(&TypeId::of::<T>())
            .and_then(|s| s.as_any().downcast_ref::<TypedStorage<T>>())
        else {
            return false;
        };
        let mut items = storage.items.write();
        let Some(existing) = items.get(&id) else {
            return false;
        };
        let Some(replacement) = f(existing.as_ref()) else {
            return false;
        };
        items.insert(id, Arc::new(replacement));
        true
    }

    /// Compact cold CPU geometry arrays on a static `MeshAsset` tagged with
    /// [`crate::MeshCpuRetention::ReleaseAfterGpuUpload`]. Returns freed heap bytes without
    /// advancing any asset change cursor, computing the hash and compacted copy outside the
    /// storage write lock so concurrent `get::<MeshAsset>()` readers never stall.
    pub fn release_mesh_cpu_geometry(&self, id: AssetId) -> usize {
        let Some(existing) = self.get(AssetHandle::<crate::MeshAsset>::new(id)) else {
            return 0;
        };
        let Some((compacted, freed)) = existing.compacted_without_cpu_geometry() else {
            return 0;
        };
        let allow_voxels = existing
            .flags
            .contains(crate::MeshFlags::ALLOW_VOXEL_FALLBACK);
        let hash = crate::compute_paged_dag_hash(&existing, allow_voxels);
        let verts = existing.positions.len() as u32;
        let tris = (existing.indices.len() / 3) as u32;
        let swapped = {
            let map = self.storages.read();
            let Some(storage) = map
                .get(&TypeId::of::<crate::MeshAsset>())
                .and_then(|s| s.as_any().downcast_ref::<TypedStorage<crate::MeshAsset>>())
            else {
                return 0;
            };
            let mut items = storage.items.write();
            match items.get(&id) {
                Some(current) if Arc::ptr_eq(current, &existing) => {
                    items.insert(id, Arc::new(compacted));
                    true
                }
                _ => false,
            }
        };
        if !swapped {
            return 0;
        }
        if let Some(rec) = self
            .records
            .write()
            .get_mut(&(TypeId::of::<crate::MeshAsset>(), id))
        {
            rec.dag_hash = Some(hash);
            rec.cached_vertices = verts;
            rec.cached_triangles = tris;
        }
        freed
    }

    pub fn iter<T: Asset>(&self) -> Vec<(AssetHandle<T>, Arc<T>)> {
        let map = self.storages.read();
        let Some(storage) = map
            .get(&TypeId::of::<T>())
            .and_then(|s| s.as_any().downcast_ref::<TypedStorage<T>>())
        else {
            return Vec::new();
        };
        storage
            .items
            .read()
            .iter()
            .map(|(&id, arc)| (AssetHandle::new(id), Arc::clone(arc)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct A;
    struct B;
    impl Asset for A {
        const TYPE_NAME: &'static str = "A";
    }
    impl Asset for B {
        const TYPE_NAME: &'static str = "B";
    }

    #[test]
    fn per_type_journal_is_bounded_and_isolates_bursts_of_other_asset_types() {
        let r = AssetRegistry::with_journal_capacity(32);
        let mut c_a = AssetCursor::new();
        let mut c_b = r.cursor_now_of::<B>();

        let b1 = r.insert_named("mat/one", B);
        // Flood unrelated type A past ring capacity.
        for i in 0..128 {
            r.insert_named(&format!("mesh/{i}"), A);
        }
        let b2 = r.insert_named("mat/two", B);

        // Type A cursor overflowed, while type-scoped cursor for B kept every single B change intact!
        assert!(r.poll_changes_of::<A>(&mut c_a).is_overflowed());
        assert_eq!(
            r.poll_changes_of::<B>(&mut c_b),
            TypedAssetDelta::Changed(vec![b1.id, b2.id])
        );
        assert!(r.poll_changes_of::<B>(&mut c_b).is_unchanged());
    }

    #[test]
    fn asset_records_are_scoped_by_type_id_without_cross_type_collision() {
        let r = AssetRegistry::new();
        let a = r.insert_named_from_path("shared/asset", "a.mesh", A);
        let b = r.insert_named_from_path("shared/asset", "b.mat", B);
        assert_eq!(a.id, b.id);
        let rec_a = r.record::<A>(a.id).expect("A record preserved");
        let rec_b = r.record::<B>(b.id).expect("B record preserved");
        assert_eq!(rec_a.type_name, "A");
        assert_eq!(rec_b.type_name, "B");
        assert_eq!(rec_a.source_path.as_deref(), Some(std::path::Path::new("a.mesh")));
        assert_eq!(rec_b.source_path.as_deref(), Some(std::path::Path::new("b.mat")));
    }
}
