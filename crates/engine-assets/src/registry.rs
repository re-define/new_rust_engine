use engine_core::{AssetHandle, AssetId};
use parking_lot::{MappedRwLockReadGuard, RwLock, RwLockReadGuard};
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

/// Mesh and, only for compacted geometry, its recovery record from the same publication.
pub struct MeshSnapshot {
    pub mesh: Arc<crate::MeshAsset>,
    pub recovery: Option<AssetRecord>,
}

/// A single lock covers both maps. Keep the hot handle lookup compact even for unnamed assets.
struct Entries<T> {
    items: HashMap<AssetId, Arc<T>>,
    records: HashMap<AssetId, AssetRecord>,
    // Only anonymous streamed publications participate in automatic retirement.
    leases: HashMap<AssetId, usize>,
}

struct TypedStorage<T: Asset> {
    entries: RwLock<Entries<T>>,
    revision: AtomicU64,
    journal: RwLock<VecDeque<AssetId>>,
    journal_capacity: usize,
}

impl<T: Asset> TypedStorage<T> {
    fn new(journal_capacity: usize) -> Self {
        Self {
            entries: RwLock::new(Entries {
                items: HashMap::new(),
                records: HashMap::new(),
                leases: HashMap::new(),
            }),
            revision: AtomicU64::new(0),
            journal: RwLock::new(VecDeque::new()),
            journal_capacity,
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
        TypedAssetDelta::Changed(
            journal
                .range(journal.len() - distance as usize..)
                .copied()
                .collect(),
        )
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
}

/// Result of polling an isolated per-type journal via [`AssetRegistry::poll_changes_of`].
/// Bulk-loading thousands of one asset type (e.g. meshes) never overflows cursors watching another type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedAssetDelta {
    /// No assets of type `T` changed since `cursor`.
    Unchanged,
    /// Exact ordered `AssetId`s of type `T` published, replaced or retired since `cursor`.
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

/// A published CPU mesh pinned by its owning scene and by submitted frames.
/// A regular hot replacement always wins over late retirement of the old mesh.
#[must_use]
pub struct StreamedMeshLease {
    id: AssetId,
    mesh: Arc<crate::MeshAsset>,
    storage: std::sync::Weak<TypedStorage<crate::MeshAsset>>,
    revision: Arc<AtomicU64>,
}

impl Drop for StreamedMeshLease {
    fn drop(&mut self) {
        let Some(storage) = self.storage.upgrade() else {
            return;
        };
        let mut entries = storage.entries.write();
        if !entries
            .items
            .get(&self.id)
            .is_some_and(|current| Arc::ptr_eq(current, &self.mesh))
        {
            return;
        }
        let Some(owners) = entries.leases.get_mut(&self.id) else {
            // A matching, permanently registered mesh was borrowed.
            return;
        };
        *owners -= 1;
        if *owners == 0 {
            entries.leases.remove(&self.id);
            entries.items.remove(&self.id);
            storage.record_change(self.id);
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

/// Open, thread-safe, type-erased Asset Registry backed by `parking_lot::RwLock` and
/// isolated per-type change journals.
/// Entities store only `AssetHandle<T>` / `AssetId`; payloads live here behind `Arc<T>`.
pub struct AssetRegistry {
    revision: Arc<AtomicU64>,
    journal_capacity: usize,
    storages: RwLock<HashMap<TypeId, Box<dyn Any + Send + Sync>>>,
}

impl Default for AssetRegistry {
    fn default() -> Self {
        Self::create_inner(DEFAULT_JOURNAL_CAPACITY)
    }
}

impl AssetRegistry {
    fn create_inner(journal_capacity: usize) -> Self {
        Self {
            revision: Arc::default(),
            journal_capacity: journal_capacity.max(1),
            storages: RwLock::new(HashMap::new()),
        }
    }

    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_journal_capacity(journal_capacity: usize) -> Arc<Self> {
        Arc::new(Self::create_inner(journal_capacity))
    }

    fn storage<T: Asset>(&self) -> Option<MappedRwLockReadGuard<'_, Arc<TypedStorage<T>>>> {
        RwLockReadGuard::try_map(self.storages.read(), |map| {
            map.get(&TypeId::of::<T>())?.downcast_ref()
        })
        .ok()
    }

    fn ensure_storage<T: Asset>(&self) -> MappedRwLockReadGuard<'_, Arc<TypedStorage<T>>> {
        self.storage::<T>().unwrap_or_else(|| {
            self.storages
                .write()
                .entry(TypeId::of::<T>())
                .or_insert_with(|| {
                    Box::new(Arc::new(TypedStorage::<T>::new(self.journal_capacity)))
                });
            self.storage::<T>().expect("registered asset type")
        })
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Current monotonic change revision for asset type `T` only (`0` if never inserted).
    pub fn type_revision<T: Asset>(&self) -> u64 {
        self.storage::<T>()
            .map_or(0, |s| s.revision.load(Ordering::Acquire))
    }

    /// Capture an `AssetCursor` positioned at the current per-type revision for `T`.
    #[inline]
    pub fn cursor_now_of<T: Asset>(&self) -> AssetCursor {
        AssetCursor::at(self.type_revision::<T>())
    }

    /// Poll incremental insertions, replacements and retirements strictly for asset type `T`.
    /// Isolated from high-volume bursts of unrelated asset types.
    pub fn poll_changes_of<T: Asset>(&self, cursor: &mut AssetCursor) -> TypedAssetDelta {
        self.storage::<T>()
            .map_or(TypedAssetDelta::Unchanged, |s| s.poll_changes(cursor))
    }

    fn insert_named_inner<T: Asset>(
        &self,
        key: &str,
        source_path: Option<PathBuf>,
        asset: T,
    ) -> AssetHandle<T> {
        let id = AssetId::from_path(key);
        self.publish(
            id,
            asset,
            Some(AssetRecord {
                id,
                key: key.to_owned(),
                type_name: T::TYPE_NAME,
                source_path,
                dag_hash: None,
                cached_vertices: 0,
                cached_triangles: 0,
            }),
        )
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
        self.storage::<T>()?
            .entries
            .read()
            .records
            .get(&id)
            .cloned()
    }

    pub fn insert_with_id<T: Asset>(&self, id: AssetId, asset: T) -> AssetHandle<T> {
        self.publish(id, asset, None)
    }

    fn publish<T: Asset>(
        &self,
        id: AssetId,
        asset: T,
        record: Option<AssetRecord>,
    ) -> AssetHandle<T> {
        let asset = Arc::new(asset);
        let previous = {
            let storage = self.ensure_storage::<T>();
            let mut entries = storage.entries.write();
            if let Some(record) = record {
                entries.records.insert(id, record);
            } else if let Some(record) = entries.records.get_mut(&id) {
                // Hot replacement retains provenance, but never the old mesh's archive.
                record.dag_hash = None;
                record.cached_vertices = 0;
                record.cached_triangles = 0;
            }
            entries.leases.remove(&id);
            let old = entries.items.insert(id, asset);
            storage.record_change(id);
            self.revision.fetch_add(1, Ordering::Release);
            old
        };
        // An asset destructor may itself access the registry.
        drop(previous);
        AssetHandle::new(id)
    }

    pub fn get<T: Asset>(&self, handle: AssetHandle<T>) -> Option<Arc<T>> {
        self.storage::<T>()?
            .entries
            .read()
            .items
            .get(&handle.id)
            .cloned()
    }

    /// Lease a cooked aggregate without overwriting another scene or named asset.
    /// Cloning this lease for a snapshot does not acquire the registry lock.
    pub fn lease_streamed_mesh(
        &self,
        id: AssetId,
        mesh: crate::MeshAsset,
    ) -> anyhow::Result<Arc<StreamedMeshLease>> {
        anyhow::ensure!(
            id.is_valid() && mesh.flags.contains(crate::MeshFlags::PROXY_HLOD),
            "invalid streamed HLOD mesh {id:?}"
        );
        let storage = self.ensure_storage::<crate::MeshAsset>();
        let mut entries = storage.entries.write();
        let mesh = if let Some(current) = entries.items.get(&id).cloned() {
            // Simultaneous worlds can share a registry. Never replace live geometry
            // just because two independently cooked catalogs generated the same key.
            anyhow::ensure!(
                current.flags == mesh.flags
                    && current.positions == mesh.positions
                    && current.indices == mesh.indices
                    && current.uvs == mesh.uvs
                    && current.normals == mesh.normals,
                "conflicting streamed mesh {id:?}"
            );
            if let Some(owners) = entries.leases.get_mut(&id) {
                *owners += 1;
            }
            current
        } else {
            let mesh = Arc::new(mesh);
            entries.items.insert(id, Arc::clone(&mesh));
            entries.leases.insert(id, 1);
            storage.record_change(id);
            self.revision.fetch_add(1, Ordering::Release);
            mesh
        };
        Ok(Arc::new(StreamedMeshLease {
            id,
            mesh,
            storage: Arc::downgrade(&storage),
            revision: Arc::clone(&self.revision),
        }))
    }

    /// Read the archive key with its mesh so a concurrent replacement cannot mix generations.
    pub fn mesh_snapshot(&self, id: AssetId) -> Option<MeshSnapshot> {
        let storage = self.storage::<crate::MeshAsset>()?;
        let entries = storage.entries.read();
        let mesh = entries.items.get(&id)?.clone();
        let recovery = if mesh.is_cpu_geometry_released() {
            entries.records.get(&id).cloned()
        } else {
            None
        };
        Some(MeshSnapshot { mesh, recovery })
    }

    /// Compact cold CPU geometry arrays on a static `MeshAsset` tagged with
    /// [`crate::MeshCpuRetention::ReleaseAfterGpuUpload`]. Only the exact uploaded allocation may
    /// be compacted. Returns the reclaimable byte count without advancing change cursors.
    pub fn release_mesh_cpu_geometry(
        &self,
        id: AssetId,
        uploaded: &Arc<crate::MeshAsset>,
    ) -> usize {
        let Some((compacted, freed)) = uploaded.compacted_without_cpu_geometry() else {
            return 0;
        };
        let hash = crate::compute_paged_dag_hash(uploaded, crate::is_voxel_dag_mesh(uploaded));
        let compacted = Arc::new(compacted);
        let Some(storage) = self.storage::<crate::MeshAsset>() else {
            return 0;
        };
        let mut entries = storage.entries.write();
        let Entries { items, records, .. } = &mut *entries;
        let (Some(current), Some(record)) = (items.get_mut(&id), records.get_mut(&id)) else {
            return 0;
        };
        if !Arc::ptr_eq(current, uploaded) {
            return 0;
        }
        record.dag_hash = Some(hash);
        record.cached_vertices = uploaded.positions.len() as u32;
        record.cached_triangles = (uploaded.indices.len() / 3) as u32;
        *current = compacted;
        freed
    }

    pub fn iter<T: Asset>(&self) -> Vec<(AssetHandle<T>, Arc<T>)> {
        let Some(storage) = self.storage::<T>() else {
            return Vec::new();
        };
        storage
            .entries
            .read()
            .items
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
    fn streamed_mesh_retirement_preserves_other_worlds_and_replacements() -> anyhow::Result<()> {
        let registry = AssetRegistry::new();
        let mut mesh = crate::primitives::unit_cube();
        mesh.flags |= crate::MeshFlags::PROXY_HLOD;
        let id = AssetId::from_path("catalog/shared");
        let handle = AssetHandle::<crate::MeshAsset>::new(id);
        let mut cursor = AssetCursor::new();
        let first = registry.lease_streamed_mesh(id, mesh.clone())?;
        let second = registry.lease_streamed_mesh(id, mesh.clone())?;
        let original = registry.get(handle).unwrap();
        let mut conflicting = mesh.clone();
        conflicting.positions[0][0] += 1.;
        assert!(
            registry
                .lease_streamed_mesh(id, conflicting.clone())
                .is_err()
        );
        drop(first);
        assert!(Arc::ptr_eq(&registry.get(handle).unwrap(), &original));
        drop(second);
        assert!(registry.get(handle).is_none());
        assert_eq!(
            registry.poll_changes_of::<crate::MeshAsset>(&mut cursor),
            TypedAssetDelta::Changed(vec![id, id])
        );
        let old = registry.lease_streamed_mesh(id, mesh)?;
        registry.insert_with_id(id, conflicting);
        let replacement = registry.get(handle).unwrap();
        drop(old);
        assert!(Arc::ptr_eq(&registry.get(handle).unwrap(), &replacement));
        let borrowed = registry.lease_streamed_mesh(id, (*replacement).clone())?;
        drop(borrowed);
        assert!(Arc::ptr_eq(&registry.get(handle).unwrap(), &replacement));
        Ok(())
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
        assert_eq!(
            rec_a.source_path.as_deref(),
            Some(std::path::Path::new("a.mesh"))
        );
        assert_eq!(
            rec_b.source_path.as_deref(),
            Some(std::path::Path::new("b.mat"))
        );
    }
}
