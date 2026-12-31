//! Conversion between live spatial actors and save data. Cross-entity links
//! belong to their owner. Only registered, self-contained data may cross a
//! despawn/respawn boundary.
use super::*;
use crate::persistence::{ActorState, DormantActor};
use anyhow::{Context, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::any::TypeId;

/// Attach to a direct spawn whose EntityId is held by an external owner.
/// The entity keeps migrating spatially and is released by that owner.
#[derive(Clone, Copy, Debug)]
pub struct KeepResident;

type Install = Box<dyn FnOnce(&mut World, EntityId)>;
struct Codec {
    name: &'static str,
    encode: fn(&World, EntityId) -> Result<Vec<u8>>,
    decode: fn(&[u8]) -> Result<Install>,
}

pub(super) struct ComponentCodecs {
    by_type: HashMap<TypeId, Codec>,
    by_name: HashMap<&'static str, TypeId>,
}

impl Default for ComponentCodecs {
    fn default() -> Self {
        let mut codecs = Self {
            by_type: HashMap::new(),
            by_name: HashMap::new(),
        };
        codecs.add::<crate::DrawDistance>("world.draw.v1");
        codecs.add::<crate::SpatialIndexed>("world.spatial.v1");
        codecs.add::<crate::MaterialInstanceComponent>("world.material-instance.v1");
        codecs.add::<crate::TextureOverrideComponent>("world.texture.v1");
        codecs
    }
}

impl ComponentCodecs {
    fn add<T: crate::Component + Serialize + DeserializeOwned>(&mut self, name: &'static str) {
        let ty = TypeId::of::<T>();
        self.by_name.insert(name, ty);
        self.by_type.insert(
            ty,
            Codec {
                name,
                encode: |w, id| {
                    Ok(postcard::to_stdvec(
                        w.component::<T>(id).context("missing streamed column")?,
                    )?)
                },
                decode: |bytes| {
                    let (value, rest) = postcard::take_from_bytes::<T>(bytes)?;
                    ensure!(rest.is_empty(), "trailing bytes in saved component");
                    Ok(Box::new(move |w, id| {
                        w.insert_component(id, value);
                    }))
                },
            },
        );
    }

    fn decode(&self, state: &ActorState) -> Result<Vec<Install>> {
        state
            .components
            .iter()
            .map(|(name, bytes)| {
                let ty = self
                    .by_name
                    .get(name.as_str())
                    .with_context(|| format!("unregistered saved component {name}"))?;
                (self.by_type[ty].decode)(bytes).with_context(|| format!("restoring {name}"))
            })
            .collect()
    }
}

impl World {
    /// Opt a self-contained table or sparse component into runtime streaming.
    /// Use a versioned wire name and register before loading. Never encode
    /// world-local handles or references to another actor as a stable identity.
    pub fn register_streamed_component<T: crate::Component + Serialize + DeserializeOwned>(
        &mut self,
        name: &'static str,
    ) -> Result<()> {
        let ty = TypeId::of::<T>();
        ensure!(
            !name.trim().is_empty() && name.len() <= 128,
            "invalid saved component name"
        );
        ensure!(
            !crate::ecs::is_spawn_column(ty) && ty != TypeId::of::<crate::GameplayTagContainer>(),
            "built-in snapshot column already has a codec"
        );
        if let Some(codec) = self.dynamic_components.by_type.get(&ty) {
            ensure!(
                codec.name == name,
                "component already registered as {}",
                codec.name
            );
            return Ok(());
        }
        ensure!(
            !self.dynamic_components.by_name.contains_key(name),
            "duplicate saved component name {name}"
        );
        self.dynamic_components.add::<T>(name);
        self.partition.bump_structural_epoch();
        Ok(())
    }

    pub(crate) fn refresh_runtime_owner(&mut self, id: EntityId) {
        if self
            .location(id)
            .is_some_and(|l| !l.is_authored() && !l.is_persistent())
        {
            self.partition.bump_structural_epoch();
        }
    }

    pub(super) fn bind_promotion(&mut self, id: EntityId, actor: PromotedActor) {
        self.partition
            .promoted
            .entry(actor.source)
            .or_default()
            .insert(actor.slot, id);
        self.insert_component(id, actor);
    }

    pub(crate) fn streamable_tags(tags: EntityTags) -> bool {
        tags.contains(EntityTags::SPATIALLY_LOADED)
            && !tags.contains(EntityTags::PERSISTENT)
            && Self::mobile_tags(tags)
    }

    pub(super) fn mobile_tags(tags: EntityTags) -> bool {
        tags.intersects(EntityTags::MOVABLE | EntityTags::DYNAMIC_BODY | EntityTags::KINEMATIC)
    }

    fn live_descriptor(&self, id: EntityId) -> Result<EntitySpawnDesc> {
        let row = self.get_row(id).context("missing dynamic row")?;
        Ok(EntitySpawnDesc {
            name: self.name(id).unwrap_or("").to_owned(),
            world_position: self.world_position(id).context("missing dynamic pose")?,
            rotation: row.transform.rot(),
            scale: row.transform.scl(),
            bounds_radius: row.bounds[3],
            tags: self.saved_tags(id, row.tags),
            mesh: self
                .component::<crate::MeshComponent>(id)
                .map_or(AssetId::INVALID, |m| m.0),
            material: self
                .component::<crate::MaterialComponent>(id)
                .map_or(AssetId::INVALID, |m| m.0),
            skeleton: self
                .component::<crate::SkeletonComponent>(id)
                .map_or(AssetId::INVALID, |m| m.0),
            physics_proxy: self
                .component::<crate::PhysicsProxyComponent>(id)
                .map_or(AssetId::INVALID, |m| m.0),
            assembly: self
                .component::<crate::AssemblyComponent>(id)
                .map_or(AssetId::INVALID, |m| m.0),
            tint: self
                .component::<crate::TintComponent>(id)
                .map_or([1.; 4], |t| t.0),
            light: self.component::<LightComponent>(id).copied(),
        })
    }

    /// None means a live owner, link, or non-serializable component pins this row.
    /// Encode and check everything before retiring the entity or changing its slot.
    pub(super) fn archive_actor(&self, id: EntityId) -> Result<Option<DormantActor>> {
        let loc = self.location(id).context("stale dynamic entity")?;
        if self.hierarchy.parent(id).is_some()
            || self.hierarchy.has_children(id)
            || self.component::<KeepResident>(id).is_some()
            || self
                .component::<crate::SkinComponent>(id)
                .is_some_and(|s| s.pose_source != id)
            || self.components.has_page_fragments(loc)
        {
            return Ok(None);
        }
        let mut components = Vec::new();
        let mut tags = Vec::new();
        let dense = self.components.entity_component_types(id, &self.registry);
        let mut base_count = 0;
        for ty in dense
            .iter()
            .copied()
            .chain(self.sparse.attached_types_for(id))
        {
            if ty == TypeId::of::<PromotedActor>() {
                continue;
            }
            if ty == TypeId::of::<crate::GameplayTagContainer>() {
                let registry = self
                    .resource::<crate::GameplayTagRegistry>()
                    .context("missing gameplay tags")?;
                for &tag in self
                    .component::<crate::GameplayTagContainer>(id)
                    .unwrap()
                    .as_slice()
                {
                    tags.push(
                        registry
                            .name(tag)
                            .context("unknown gameplay tag")?
                            .to_owned(),
                    );
                }
            } else if let Some(codec) = self.dynamic_components.by_type.get(&ty) {
                let bytes =
                    (codec.encode)(self, id).with_context(|| format!("saving {}", codec.name))?;
                // A non-round-trippable serde implementation must fail while the live row still exists.
                drop((codec.decode)(&bytes).with_context(|| format!("checking {}", codec.name))?);
                components.push((codec.name.to_owned(), bytes));
            } else if crate::ecs::is_spawn_column(ty) {
                base_count += 1;
            } else {
                return Ok(None);
            }
        }
        let desc = self.live_descriptor(id)?;
        // Explicit column edits can produce a shape no EntitySpawnDesc can encode.
        let mut required = 0;
        for ty in crate::ecs::descriptor_columns(&desc) {
            if !dense.contains(&ty) {
                return Ok(None);
            }
            required += 1;
        }
        if required != base_count {
            return Ok(None);
        }
        components.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let origin = if loc.is_authored() {
            Some(PromotedActor {
                source: loc.chunk_coord(),
                slot: (
                    Layer::from_source(loc.source_layer()),
                    loc.source_row() as usize,
                ),
            })
        } else {
            self.component::<PromotedActor>(id)
                .copied()
                .filter(|_| self.source_coord(id, loc).is_some())
        };
        DormantActor::pack(
            origin,
            &ActorState {
                desc,
                tags,
                components,
            },
        )
        .map(Some)
    }

    pub(super) fn wake_actor(&mut self, coord: IVec3) -> Result<()> {
        let row = self
            .persistence
            .dormant
            .last(coord)
            .context("missing saved actor")?;
        let origin = row.origin;
        let state = row.state()?;
        let install = self.dynamic_components.decode(&state)?;
        let tags = state.desc.tags;
        // Check the destination before claiming a slot. Slight overhang is
        // intentional when the actor crossed an edge inside migration hysteresis.
        let id = self.spawn_inner(state.desc, SpawnOwner::Restored(coord))?;
        self.begin_structural_scope();
        // A solver must opt back in under the new handle. A stale PHYSICS_ACTIVE
        // bit would otherwise hide the activation edge from BodyBindings.
        self.set_entity_activity(id, SystemActivity::NONE);
        self.persistence.dormant.pop(coord);
        if let Some(actor) = origin {
            self.registry.locations[id.index as usize]
                .set_source(actor.slot.1 as u32, actor.slot.0 as u8);
            self.bind_promotion(id, actor);
        }
        for name in &state.tags {
            self.add_gameplay_tag(id, name);
        }
        for put in install {
            put(self, id);
        }
        self.emit_structural(crate::StructuralEvent::Spawned {
            entity: id,
            activated: true,
            tags,
        });
        self.end_structural_scope();
        Ok(())
    }

    /// A save taken between streaming passes also captures eligible live runtime
    /// actors. The original world and its source suppression are unchanged.
    pub fn snapshot_persistence(&self) -> Result<crate::WorldPersistenceStore> {
        let mut save = self.persistence.clone();
        for (&coord, chunk) in &self.spatial.chunks {
            for &bid in &chunk.blocks {
                let authored = self.spatial.arena.header(bid).archetype_id != 0;
                if authored && !chunk.has_moved_rows {
                    continue;
                }
                let bytes = self.spatial.arena.block_bytes(bid);
                for (&id, &tags) in block_soa::ids(bytes).iter().zip(block_soa::tags(bytes)) {
                    let loc = &self.registry.locations[id.index as usize];
                    if (!authored || loc.moved())
                        && Self::streamable_tags(tags)
                        && let Some(row) = self.archive_actor(id)?
                    {
                        let destination = self.crossing(id, loc).map_or(coord, |req| req.to_chunk);
                        anyhow::ensure!(
                            EntityLocation::supports_chunk(destination),
                            "invalid snapshot cell {destination:?}"
                        );
                        save.dormant.push(destination, row)?;
                    }
                }
            }
        }
        Ok(save)
    }
}
