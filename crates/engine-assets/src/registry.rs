use engine_core::{AssetHandle, AssetId, UntypedAssetRef};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::{Arc, RwLock};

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
}

impl<T: Asset> Default for TypedStorage<T> {
    fn default() -> Self {
        Self {
            items: RwLock::new(HashMap::new()),
        }
    }
}

impl<T: Asset> ErasedStorage for TypedStorage<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Independent per-consumer revision cursor into `AssetRegistry`'s change journal.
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

/// Typed result of polling `AssetRegistry::poll_changes(&mut cursor)`.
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

/// Open, thread-safe, type-erased Asset Registry.
/// Entities store only `AssetHandle<T>` / `AssetId`; payloads live here behind `Arc<T>`.
#[derive(Default)]
pub struct AssetRegistry {
    revision: std::sync::atomic::AtomicU64,
    // Independent render, animation and physics readers never consume each other's updates.
    journal: RwLock<VecDeque<UntypedAssetRef>>,
    storages: RwLock<HashMap<TypeId, Box<dyn ErasedStorage>>>,
}

impl AssetRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Capture an `AssetCursor` positioned at the current registry revision.
    #[inline]
    pub fn cursor_now(&self) -> AssetCursor {
        AssetCursor::at(self.revision())
    }

    /// Poll incremental asset insertions/replacements since `cursor`, advancing `cursor` atomically.
    pub fn poll_changes(&self, cursor: &mut AssetCursor) -> AssetDelta {
        if self.revision() == cursor.revision {
            return AssetDelta::Unchanged;
        }
        let journal = self.journal.read().unwrap();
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

    fn register_asset_type<T: Asset>(&self) {
        let mut map = self.storages.write().unwrap();
        map.entry(TypeId::of::<T>())
            .or_insert_with(|| Box::new(TypedStorage::<T>::default()));
    }

    fn ensure_storage<T: Asset>(&self) {
        if !self
            .storages
            .read()
            .unwrap()
            .contains_key(&TypeId::of::<T>())
        {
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
        let map = self.storages.read().unwrap();
        let storage = map
            .get(&TypeId::of::<T>())
            .unwrap()
            .as_any()
            .downcast_ref::<TypedStorage<T>>()
            .unwrap();
        storage.items.write().unwrap().insert(id, Arc::new(asset));
        let mut journal = self.journal.write().unwrap();
        if journal.len() == 4096 {
            journal.pop_front();
        }
        journal.push_back(AssetHandle::<T>::new(id).untyped());
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        AssetHandle::new(id)
    }

    pub fn get<T: Asset>(&self, handle: AssetHandle<T>) -> Option<Arc<T>> {
        let map = self.storages.read().unwrap();
        let storage = map
            .get(&TypeId::of::<T>())?
            .as_any()
            .downcast_ref::<TypedStorage<T>>()?;
        storage.items.read().unwrap().get(&handle.id).cloned()
    }

    pub fn iter<T: Asset>(&self) -> Vec<(AssetHandle<T>, Arc<T>)> {
        let map = self.storages.read().unwrap();
        let Some(storage) = map
            .get(&TypeId::of::<T>())
            .and_then(|s| s.as_any().downcast_ref::<TypedStorage<T>>())
        else {
            return Vec::new();
        };
        storage
            .items
            .read()
            .unwrap()
            .iter()
            .map(|(&id, arc)| (AssetHandle::new(id), Arc::clone(arc)))
            .collect()
    }
}

#[test]
fn asset_changes_are_typed_bounded_and_repeatable() {
    struct A;
    struct B;
    impl Asset for A {
        const TYPE_NAME: &'static str = "A";
    }
    impl Asset for B {
        const TYPE_NAME: &'static str = "B";
    }
    let r = AssetRegistry::new();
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
    for _ in 0..4096 {
        r.insert_named("same", A);
    }
    let overflow = r.poll_changes(&mut c_stale);
    assert!(overflow.is_overflowed());
    assert!(overflow.any_of::<B>(|_| false));
    assert_eq!(r.poll_changes(&mut c_end).as_slice().unwrap().len(), 4096);
}
