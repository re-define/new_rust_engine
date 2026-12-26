//! Extensible typed frame-packet extension bag (`SnapshotExtensions`) attached to `RenderSnapshot`.
//!
//! Allows built-in subsystems (VFX, RVT, Environment) and downstream plugins to attach
//! immutable per-frame payloads extracted from `World` without modifying `RenderSnapshot`
//! or round-tripping temporary packets back through `World` resources.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

/// Transient world-space point light injected by non-ECS producers (e.g., Niagara VFX bursts)
/// via [`SnapshotExtensions`], decoupling `engine-render-core` from `engine-vfx`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DynamicPointLight {
    pub position: [f64; 3],
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
    pub radius: f32,
}

/// Ordered per-frame transient dynamic point lights published into [`SnapshotExtensions`].
#[derive(Clone, Debug, Default)]
pub struct DynamicLightPacket(pub Vec<DynamicPointLight>);

/// Cheaply cloneable (`Arc`-backed) map of immutable per-frame subsystem packets.
#[derive(Clone, Default)]
pub struct SnapshotExtensions {
    entries: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
}

impl SnapshotExtensions {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace a typed immutable frame payload `T`.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.entries.insert(TypeId::of::<T>(), Arc::new(value));
    }

    /// Insert a pre-wrapped `Arc<T>` payload without extra allocation.
    pub fn insert_arc<T: Send + Sync + 'static>(&mut self, value: Arc<T>) {
        self.entries.insert(TypeId::of::<T>(), value);
    }

    /// Borrow a typed immutable payload if extracted this frame.
    #[inline]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.entries
            .get(&TypeId::of::<T>())
            .and_then(|arc| arc.downcast_ref::<T>())
    }

    /// Remove and return the `Arc<T>` payload if present.
    pub fn remove<T: Send + Sync + 'static>(&mut self) -> Option<Arc<T>> {
        self.entries
            .remove(&TypeId::of::<T>())
            .and_then(|arc| arc.downcast::<T>().ok())
    }

    #[inline]
    pub fn contains<T: Send + Sync + 'static>(&self) -> bool {
        self.entries.contains_key(&TypeId::of::<T>())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_extensions_store_clone_and_retrieve_typed_packets() {
        #[derive(Debug, PartialEq, Eq)]
        struct CustomWaterPacket(u32);

        let mut ext = SnapshotExtensions::new();
        assert!(ext.is_empty());
        ext.insert(CustomWaterPacket(42));
        assert_eq!(ext.len(), 1);
        assert!(ext.contains::<CustomWaterPacket>());

        let cloned = ext.clone();
        assert_eq!(cloned.get::<CustomWaterPacket>(), Some(&CustomWaterPacket(42)));
        assert_eq!(ext.remove::<CustomWaterPacket>(), Some(Arc::new(CustomWaterPacket(42))));
        assert!(ext.is_empty());
        // Clone stays intact via Arc sharing.
        assert_eq!(cloned.get::<CustomWaterPacket>(), Some(&CustomWaterPacket(42)));
    }
}
