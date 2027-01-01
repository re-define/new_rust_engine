//! Extensible typed frame-packet extension bag (`SnapshotExtensions`) attached to `RenderSnapshot`.
//!
//! Allows built-in subsystems (VFX, RVT, Environment) and downstream plugins to attach
//! immutable per-frame payloads extracted from `World` without modifying `RenderSnapshot`
//! or round-tripping temporary packets back through `World` resources.

use anyhow::{Result, bail};
use std::any::{Any, TypeId, type_name};
use std::collections::{HashMap, hash_map::Entry};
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

    /// A single producer owns this slot. Use [`Self::merge`] for ordered contributions.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) -> Result<()> {
        self.insert_arc(Arc::new(value))
    }

    /// Duplicate publication leaves the original packet intact.
    pub fn insert_arc<T: Send + Sync + 'static>(&mut self, value: Arc<T>) -> Result<()> {
        match self.entries.entry(TypeId::of::<T>()) {
            Entry::Occupied(_) => bail!("duplicate snapshot packet {}", type_name::<T>()),
            Entry::Vacant(slot) => {
                slot.insert(value);
                Ok(())
            }
        }
    }

    /// Append to a packet in extractor order. Keep previous snapshots and
    /// externally shared artwork intact, including when a weak owner exists.
    pub fn merge<T: Clone + Default + Send + Sync + 'static>(&mut self) -> &mut T {
        let slot = self
            .entries
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(T::default()));
        if Arc::get_mut(slot).is_none() {
            *slot = Arc::new(
                slot.downcast_ref::<T>()
                    .expect("packet type matches key")
                    .clone(),
            );
        }
        Arc::get_mut(slot)
            .and_then(|value| value.downcast_mut::<T>())
            .expect("exclusive snapshot packet with matching type")
    }

    /// Borrow a typed immutable payload if extracted this frame.
    #[inline]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.entries.get(&TypeId::of::<T>()).map(|arc| {
            arc.downcast_ref::<T>()
                .expect("snapshot packet type must match its key")
        })
    }

    /// Remove and return the `Arc<T>` payload if present.
    pub fn remove<T: Send + Sync + 'static>(&mut self) -> Option<Arc<T>> {
        self.entries.remove(&TypeId::of::<T>()).map(|arc| {
            arc.downcast::<T>()
                .expect("snapshot packet type must match its key")
        })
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

#[test]
fn replacing_a_packet_preserves_the_in_flight_snapshot() -> Result<()> {
    let packet = Arc::new(DynamicLightPacket(vec![DynamicPointLight::default()]));
    let mut next = SnapshotExtensions::new();
    next.insert_arc(packet.clone())?;
    let mut in_flight = next.clone();
    let duplicate = next.insert(DynamicLightPacket::default()).unwrap_err();
    assert!(duplicate.to_string().contains("DynamicLightPacket"));
    next.merge::<DynamicLightPacket>()
        .0
        .push(DynamicPointLight {
            intensity: 12.,
            ..Default::default()
        });
    assert_eq!(packet.0.len(), 1);
    let lights = &next.get::<DynamicLightPacket>().unwrap().0;
    assert_eq!((lights.len(), lights[1].intensity), (2, 12.));
    assert!(Arc::ptr_eq(
        &in_flight.remove::<DynamicLightPacket>().unwrap(),
        &packet
    ));
    assert!(in_flight.is_empty());
    next.remove::<DynamicLightPacket>().unwrap();
    next.insert(DynamicLightPacket::default())?;
    assert!(next.get::<DynamicLightPacket>().unwrap().0.is_empty());
    Ok(())
}
