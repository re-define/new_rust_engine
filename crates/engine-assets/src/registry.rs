use engine_core::{AssetHandle, AssetId, UntypedAssetRef};
use parking_lot::RwLock;
use std::any::{Any, TypeId};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Default ring capacity for both the global and per-type change journals.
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

/// Independent per-consumer revision cursor into `AssetRegistry`'s global or per-type change journal.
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

/// Typed result of polling `AssetRegistry::poll_changes(&mut cursor)` on the global journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetDelta {
    /// No assets changed since `cursor`.
    Unchanged,
    /// Exact ordered sequence of assets inserted or replaced since `cursor`.
    Changed(Vec<UntypedAssetRef>),
    /// Change journal overflowed before `cursor` caught up; consumer must conservatively rebuild.
    Overflowed,
}

impl AssetDelta {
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

    /// Returns `Some(&[])` when unchanged, `Some(slice)` when changed, or `None` on overflow.
    #[inline]
    pub fn as_slice(&self) -> Option<&[UntypedAssetRef]> {
        match self {
            Self::Unchanged => Some(&[]),
            Self::Changed(v) => Some(v.as_slice()),
            Self::Overflowed => None,
        }
    }

    /// Iterate `AssetId`s matching asset type `T`, or `None` on journal overflow.
    pub fn ids_of<T: Asset>(&self) -> Option<impl Iterator<Item = AssetId> + '_> {
        self.as_slice()
            .map(|slice| slice.iter().filter_map(|r| r.cast::<T>().map(|h| h.id)))
    }

    /// True if journal overflowed or any changed asset of type `T` satisfies `pred`.
    pub fn any_of<T: Asset>(&self, pred: impl Fn(AssetId) -> bool) -> bool {
        match self.as_slice() {
            Some(slice) => slice
                .iter()
                .filter_map(|r| r.cast::<T>().map(|h| h.id))
                .any(pred),
            None => true,
        }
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
/// both a global journal and isolated per-type change journals.
/// Entities store only `AssetHandle<T>` / `AssetId`; payloads live here behind `Arc<T>`.
pub struct AssetRegistry {
    revision: AtomicU64,
    journal_capacity: usize,
    // Independent render, animation and physics readers never consume each other's updates.
    journal: RwLock<VecDeque<UntypedAssetRef>>,
    storages: RwLock<HashMap<TypeId, Box<dyn ErasedStorage>>>,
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
            journal: RwLock::new(VecDeque::new()),
            storages: RwLock::new(HashMap::new()),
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

    /// Capture an `AssetCursor` positioned at the current global registry revision.
    #[inline]
    pub fn cursor_now(&self) -> AssetCursor {
        AssetCursor::at(self.revision())
    }

    /// Capture an `AssetCursor` positioned at the current per-type revision for `T`.
    #[inline]
    pub fn cursor_now_of<T: Asset>(&self) -> AssetCursor {
        AssetCursor::at(self.type_revision::<T>())
    }

    /// Poll incremental asset insertions/replacements since `cursor` across all asset types.
    pub fn poll_changes(&self, cursor: &mut AssetCursor) -> AssetDelta {
        if self.revision() == cursor.revision {
            return AssetDelta::Unchanged;
        }
        let journal = self.journal.read();
        let current = self.revision();
        let since = cursor.revision;
        cursor.revision = current;
        let Some(distance) = current
            .checked_sub(since)
            .filter(|&n| n <= journal.len() as u64)
        else {
            return AssetDelta::Overflowed;
        };
        if distance == 0 {
            return AssetDelta::Unchanged;
        }
        AssetDelta::Changed(
            journal
                .range(journal.len() - distance as usize..)
                .copied()
                .collect(),
        )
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

    /// Insert or replace an asset under a stable key/path and return its typed `AssetHandle<T>`.
    pub fn insert_named<T: Asset>(&self, key: &str, asset: T) -> AssetHandle<T> {
        let id = AssetId::from_path(key);
        self.insert_with_id(id, asset)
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
        let mut journal = self.journal.write();
        if journal.len() >= self.journal_capacity {
            journal.pop_front();
        }
        journal.push_back(AssetHandle::<T>::new(id).untyped());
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
    /// advancing any asset change cursor.
    pub fn release_mesh_cpu_geometry(&self, id: AssetId) -> usize {
        let mut freed = 0usize;
        self.compact_in_place::<crate::MeshAsset>(id, |mesh| {
            let (compacted, bytes) = mesh.compacted_without_cpu_geometry()?;
            freed = bytes;
            Some(compacted)
        });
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
    fn asset_changes_are_typed_bounded_and_repeatable() {
        let r = AssetRegistry::with_journal_capacity(64);
        let a = r.insert_named("same", A);
        let mut c_first = r.cursor_now();
        let mut c_zero = AssetCursor::new();
        let b = r.insert_named("same", B);

        let delta = r.poll_changes(&mut c_first);
        assert_eq!(delta, AssetDelta::Changed(vec![b.untyped()]));
        assert_eq!(delta.ids_of::<B>().unwrap().collect::<Vec<_>>(), vec![b.id]);
        assert!(delta.ids_of::<A>().unwrap().next().is_none());
        assert!(r.poll_changes(&mut c_first).is_unchanged());

        let from_zero = r.poll_changes(&mut c_zero);
        assert_eq!(
            from_zero,
            AssetDelta::Changed(vec![a.untyped(), b.untyped()])
        );

        let mut c_stale = AssetCursor::at(1);
        let mut c_end = r.cursor_now();
        for _ in 0..64 {
            r.insert_named("same", A);
        }
        let overflow = r.poll_changes(&mut c_stale);
        assert!(overflow.is_overflowed());
        assert!(overflow.any_of::<B>(|_| false));
        assert_eq!(r.poll_changes(&mut c_end).as_slice().unwrap().len(), 64);
    }

    #[test]
    fn per_type_journal_isolates_bursts_of_other_asset_types() {
        let r = AssetRegistry::with_journal_capacity(32);
        let mut c_global = r.cursor_now();
        let mut c_b = r.cursor_now_of::<B>();

        let b1 = r.insert_named("mat/one", B);
        // Flood unrelated type A past global ring capacity.
        for i in 0..128 {
            r.insert_named(&format!("mesh/{i}"), A);
        }
        let b2 = r.insert_named("mat/two", B);

        // Global cursor overflowed, while type-scoped cursor for B kept every single B change intact!
        assert!(r.poll_changes(&mut c_global).is_overflowed());
        assert_eq!(
            r.poll_changes_of::<B>(&mut c_b),
            TypedAssetDelta::Changed(vec![b1.id, b2.id])
        );
        assert!(r.poll_changes_of::<B>(&mut c_b).is_unchanged());
    }
}
