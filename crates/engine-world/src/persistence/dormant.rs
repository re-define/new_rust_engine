//! Cold actor storage is indexed by current Z/X/Y for demand, and by immutable
//! source slot for suppression. Neither index contains a live EntityId.
use super::*;
use crate::world::{DirectKey, Layer, PromotedActor};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

type Key = (i32, i32, i32);
type Cells = BTreeMap<Key, Vec<DormantActor>>;

fn key(c: IVec3) -> Key {
    (c.z, c.x, c.y)
}
fn coord(&(z, x, y): &Key) -> IVec3 {
    IVec3::new(x, y, z)
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ActorState {
    pub desc: EntitySpawnDesc,
    pub tags: Vec<String>,
    pub components: Vec<(String, Vec<u8>)>,
}

impl ActorState {
    // Keep the versioned name inside the component packet. Strip it before
    // decoding project-owned components.
    pub fn take_identity(&mut self) -> Result<Option<DirectKey>> {
        let Ok(index) = self
            .components
            .binary_search_by(|c| c.0.as_str().cmp(DirectKey::CODEC))
        else {
            return Ok(None);
        };
        let (_, payload) = self.components.remove(index);
        let (key, rest) = postcard::take_from_bytes::<DirectKey>(&payload)
            .context("decoding a persistent actor identity")?;
        ensure!(rest.is_empty(), "trailing bytes in actor identity");
        Ok(Some(key))
    }
}

/// Transient admission data. The cold index allocates only for named actors.
pub(crate) struct ArchivedActor {
    row: DormantActor,
    identity: Option<DirectKey>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct DormantActor {
    pub origin: Option<PromotedActor>,
    // Keep a single packed allocation. No retained column, asset Arc, or per-field capacity.
    payload: Box<[u8]>,
}

impl ArchivedActor {
    pub fn pack(
        origin: Option<PromotedActor>,
        mut state: ActorState,
        identity: Option<DirectKey>,
    ) -> Result<Self> {
        ensure!(
            state.desc.valid_for_streaming(),
            "invalid dynamic actor snapshot"
        );
        if let Some(name) = identity {
            state
                .components
                .push((DirectKey::CODEC.to_owned(), postcard::to_stdvec(&name)?));
        }
        state.components.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let payload = postcard::to_stdvec(&state)?.into_boxed_slice();
        Ok(Self {
            row: DormantActor { origin, payload },
            identity,
        })
    }
}

impl DormantActor {
    pub fn state(&self) -> Result<ActorState> {
        let (s, rest) = postcard::take_from_bytes::<ActorState>(&self.payload)
            .context("decoding a dormant actor")?;
        ensure!(
            rest.is_empty()
                && s.desc.valid_for_streaming()
                && s.desc.tags.contains(EntityTags::SPATIALLY_LOADED)
                && !s
                    .desc
                    .tags
                    .intersects(EntityTags::PHYSICS_ACTIVE | EntityTags::UAF_ACTIVE),
            "invalid dormant actor descriptor"
        );
        ensure!(
            s.tags.iter().all(|name| !name.trim().is_empty()),
            "empty gameplay tag"
        );
        ensure!(
            s.components.windows(2).all(|p| p[0].0 < p[1].0),
            "ambiguous saved component keys"
        );
        Ok(s)
    }
}

#[derive(Clone, Default, Debug, Serialize)]
#[serde(transparent)]
pub(crate) struct DormantActors {
    cells: Cells,
    #[serde(skip)]
    sources: HashMap<IVec3, HashMap<(Layer, usize), IVec3>>,
    #[serde(skip)]
    named: HashMap<DirectKey, IVec3>,
    #[serde(skip)]
    len: usize,
}

impl<'de> Deserialize<'de> for DormantActors {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut actors = Self::default();
        for (k, rows) in Cells::deserialize(de)? {
            let c = coord(&k);
            if rows.is_empty() || !crate::EntityLocation::supports_chunk(c) {
                return Err(Error::custom("invalid dormant actor cell"));
            }
            for row in rows {
                let mut state = row.state().map_err(Error::custom)?;
                let identity = state.take_identity().map_err(Error::custom)?;
                actors
                    .push(c, ArchivedActor { row, identity })
                    .map_err(Error::custom)?;
            }
        }
        Ok(actors)
    }
}

impl DormantActors {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    pub fn coords(&self) -> impl Iterator<Item = IVec3> + '_ {
        self.cells.keys().map(coord)
    }

    pub fn entities(&self) -> impl Iterator<Item = (IVec3, EntitySpawnDesc)> + '_ {
        self.cells.iter().flat_map(|(k, rows)| {
            rows.iter().map(move |row| {
                (
                    coord(k),
                    row.state().expect("validated immutable actor").desc,
                )
            })
        })
    }

    pub fn candidates(&self, windows: impl Iterator<Item = (IVec3, i32)>, out: &mut Vec<IVec3>) {
        out.clear();
        if self.is_empty() {
            return;
        }
        for (c, r) in windows {
            // Very large explicit radii must not walk billions of empty grid rows.
            if (r as usize).saturating_mul(2) >= self.cells.len() {
                out.clear();
                out.extend(self.coords());
                return;
            }
            for z in c.z.saturating_sub(r)..=c.z.saturating_add(r) {
                let lo = (z, c.x.saturating_sub(r), i32::MIN);
                let hi = (z, c.x.saturating_add(r), i32::MAX);
                out.extend(self.cells.range(lo..=hi).map(|(k, _)| coord(k)));
            }
        }
        out.sort_unstable_by_key(|&c| key(c));
        out.dedup();
    }

    pub fn slots(&self, c: IVec3) -> Option<&HashMap<(Layer, usize), IVec3>> {
        self.sources.get(&c)
    }

    pub fn destination(&self, name: DirectKey) -> Option<IVec3> {
        self.named.get(&name).copied()
    }

    pub(super) fn has_named_actors(&self) -> bool {
        !self.named.is_empty()
    }

    pub fn push(&mut self, c: IVec3, actor: ArchivedActor) -> Result<()> {
        let ArchivedActor { row, identity } = actor;
        if let Some(name) = identity {
            ensure!(
                row.origin.is_none(),
                "saved actor has both direct and source identities"
            );
            ensure!(
                !self.named.contains_key(&name),
                "duplicate saved actor identity {name:?}"
            );
            self.named.insert(name, c);
        }
        if let Some(from) = row.origin {
            ensure!(
                crate::EntityLocation::supports_chunk(from.source)
                    && from.slot.1 <= crate::world::registry::SOURCE_ROW_MASK as usize,
                "invalid saved source {from:?}"
            );
            let slots = self.sources.entry(from.source).or_default();
            ensure!(
                !slots.contains_key(&from.slot),
                "duplicate dormant source {from:?}"
            );
            slots.insert(from.slot, c);
        }
        self.cells.entry(key(c)).or_default().push(row);
        self.len += 1;
        Ok(())
    }

    pub fn last(&self, c: IVec3) -> Option<&DormantActor> {
        self.cells.get(&key(c))?.last()
    }

    // Consume after a successful spawn. An unavailable block or codec leaves
    // both the snapshot and the source suppression intact for a future retry.
    pub fn pop(&mut self, c: IVec3, identity: Option<DirectKey>) {
        let rows = self.cells.get_mut(&key(c)).expect("restoring saved row");
        let row = rows.pop().expect("non-empty saved cell");
        if rows.is_empty() {
            self.cells.remove(&key(c));
        }
        if let Some(from) = row.origin {
            self.unmap(from);
        }
        if let Some(key) = identity {
            let dest = self.named.remove(&key);
            debug_assert_eq!(dest, Some(c));
        }
        self.len -= 1;
    }

    fn unmap(&mut self, from: PromotedActor) {
        let slots = self.sources.get_mut(&from.source).expect("indexed source");
        slots.remove(&from.slot);
        if slots.is_empty() {
            self.sources.remove(&from.source);
        }
    }

    pub fn forget_slot(&mut self, source: IVec3, slot: AuthoredSlotKey) {
        let slot = (Layer::from_source(slot.layer as u8), slot.index as usize);
        let Some(&c) = self.sources.get(&source).and_then(|s| s.get(&slot)) else {
            return;
        };
        let from = PromotedActor { source, slot };
        let rows = self.cells.get_mut(&key(c)).expect("indexed cell");
        let i = rows
            .iter()
            .position(|row| row.origin == Some(from))
            .expect("indexed row");
        rows.swap_remove(i);
        if rows.is_empty() {
            self.cells.remove(&key(c));
        }
        self.unmap(from);
        self.len -= 1;
    }

    /// A replaced blueprint cannot inherit old identities. Keep actors at
    /// their current coordinates as direct spawns, like live promotions.
    pub fn detach_source(&mut self, c: IVec3) {
        let Some(slots) = self.sources.remove(&c) else {
            return;
        };
        for dest in slots.into_values().collect::<HashSet<_>>() {
            for row in self.cells.get_mut(&key(dest)).expect("indexed cell") {
                if row.origin.is_some_and(|o| o.source == c) {
                    row.origin = None;
                }
            }
        }
    }

    pub fn clear_chunk(&mut self, c: IVec3) {
        if let Some(rows) = self.cells.remove(&key(c)) {
            self.named.retain(|_, coord| *coord != c);
            self.len -= rows.len();
            for from in rows.into_iter().filter_map(|r| r.origin) {
                self.unmap(from);
            }
        }
        if let Some(slots) = self.sources.remove(&c) {
            for dest in slots.into_values().collect::<HashSet<_>>() {
                let rows = self.cells.get_mut(&key(dest)).expect("indexed cell");
                let count = rows.len();
                rows.retain(|row| row.origin.is_none_or(|o| o.source != c));
                self.len -= count - rows.len();
                if rows.is_empty() {
                    self.cells.remove(&key(dest));
                }
            }
        }
    }

    pub fn validate_sources(&self, store: &WorldPersistenceStore) -> Result<()> {
        for (&source, slots) in &self.sources {
            for &(layer, i) in slots.keys() {
                if let Some(layer) = AuthoredLayerKind::from_u8(layer as u8) {
                    ensure!(
                        !store.is_destroyed(
                            source,
                            AuthoredSlotKey {
                                layer,
                                index: i as u32
                            }
                        ),
                        "dormant actor uses destroyed slot in {source:?}"
                    );
                } else {
                    ensure!(
                        store
                            .chunk_delta(source)
                            .is_some_and(|d| i < d.runtime_entities.len()),
                        "missing runtime source slot {i} in {source:?}"
                    );
                }
            }
        }
        Ok(())
    }
}
