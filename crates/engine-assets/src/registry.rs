use engine_core::{AssetHandle, AssetId, UntypedAssetRef};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::{Arc, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetState {
    Unloaded,
    Loading,
    Resident,
    Failed,
}

/// Any new asset category implements `Asset` and registers dynamically with `AssetRegistry`
/// without altering core `Entity` structures.
pub trait Asset: Send + Sync + 'static {
    const TYPE_NAME: &'static str;
}

trait ErasedStorage: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn state(&self, id: AssetId) -> AssetState;
    fn count(&self) -> usize;
}

struct TypedStorage<T: Asset> {
    items: RwLock<HashMap<AssetId, Arc<T>>>,
    states: RwLock<HashMap<AssetId, AssetState>>,
}

impl<T: Asset> Default for TypedStorage<T> {
    fn default() -> Self {
        Self {
            items: RwLock::new(HashMap::new()),
            states: RwLock::new(HashMap::new()),
        }
    }
}

impl<T: Asset> ErasedStorage for TypedStorage<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn state(&self, id: AssetId) -> AssetState {
        self.states
            .read()
            .unwrap()
            .get(&id)
            .copied()
            .unwrap_or(AssetState::Unloaded)
    }

    fn count(&self) -> usize {
        self.items.read().unwrap().len()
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

    /// None means that the reader must rebuild its projection. The returned
    /// revision is captured under the same lock as the copied journal tail.
    pub fn changes_since(&self, since: u64) -> (u64, Option<Vec<UntypedAssetRef>>) {
        if self.revision() == since {
            return (since, Some(Vec::new()));
        }
        let journal = self.journal.read().unwrap();
        let current = self.revision();
        let Some(distance) = current
            .checked_sub(since)
            .filter(|&n| n <= journal.len() as u64)
        else {
            return (current, None);
        };
        (
            current,
            Some(
                journal
                    .range(journal.len() - distance as usize..)
                    .copied()
                    .collect(),
            ),
        )
    }

    pub fn register_asset_type<T: Asset>(&self) {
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
        storage
            .states
            .write()
            .unwrap()
            .insert(id, AssetState::Resident);
        let mut journal = self.journal.write().unwrap();
        if journal.len() == 4096 {
            journal.pop_front();
        }
        journal.push_back(AssetHandle::<T>::new(id).untyped());
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        AssetHandle::new(id)
    }

    pub fn mark_loading<T: Asset>(&self, handle: AssetHandle<T>) {
        self.ensure_storage::<T>();
        let map = self.storages.read().unwrap();
        let storage = map
            .get(&TypeId::of::<T>())
            .unwrap()
            .as_any()
            .downcast_ref::<TypedStorage<T>>()
            .unwrap();
        storage
            .states
            .write()
            .unwrap()
            .insert(handle.id, AssetState::Loading);
    }

    pub fn get<T: Asset>(&self, handle: AssetHandle<T>) -> Option<Arc<T>> {
        let map = self.storages.read().unwrap();
        let storage = map
            .get(&TypeId::of::<T>())?
            .as_any()
            .downcast_ref::<TypedStorage<T>>()?;
        storage.items.read().unwrap().get(&handle.id).cloned()
    }

    pub fn state<T: Asset>(&self, handle: AssetHandle<T>) -> AssetState {
        let map = self.storages.read().unwrap();
        map.get(&TypeId::of::<T>())
            .map(|s| s.state(handle.id))
            .unwrap_or(AssetState::Unloaded)
    }

    pub fn count<T: Asset>(&self) -> usize {
        let map = self.storages.read().unwrap();
        map.get(&TypeId::of::<T>()).map_or(0, |s| s.count())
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
    let first = r.revision();
    let b = r.insert_named("same", B);
    let (end, delta) = r.changes_since(first);
    assert_eq!(delta, Some(vec![b.untyped()]));
    assert_eq!(r.changes_since(0).1, Some(vec![a.untyped(), b.untyped()]));
    for _ in 0..4096 {
        r.insert_named("same", A);
    }
    assert!(r.changes_since(first).1.is_none());
    assert_eq!(r.changes_since(end).1.unwrap().len(), 4096);
}
