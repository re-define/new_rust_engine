//! Resolve the desired representation before extraction. Keep the immutable
//! catalog for rereads and charge each distinct decoded aggregate exactly once.
use super::*;
use crate::StreamingConfig;
use engine_assets::StreamedMeshLease;

impl Archive {
    pub(crate) fn cold(&self, page: &StaticPage) -> bool {
        page.is_aggregate() && !self.resident.contains_key(&page.mesh)
    }

    pub(in crate::static_scene) fn lease(&self, id: AssetId) -> Arc<StreamedMeshLease> {
        Arc::clone(&self.resident[&id].lease)
    }

    pub(in crate::static_scene) fn stats(&self) -> ArchiveStats {
        ArchiveStats {
            resident_meshes: self.resident.len(),
            pending_meshes: self.pending.len(),
            ..self.stats
        }
    }

    fn install_mesh(
        &mut self,
        assets: &AssetRegistry,
        id: AssetId,
        mesh: MeshAsset,
        changes: &mut Vec<(u32, bool)>,
    ) -> Result<()> {
        debug_assert!(!self.resident.contains_key(&id));
        let bytes = mesh.cpu_geometry_bytes() as u64;
        let lease = assets.lease_streamed_mesh(id, mesh)?;
        self.resident.insert(
            id,
            Resident {
                lease,
                bytes,
                idle_since: None,
            },
        );
        self.stats.decoded_bytes += bytes;
        self.stats.loads += 1;
        changes.extend(self.by_mesh[&id].iter().map(|&i| (i, false)));
        Ok(())
    }

    fn set_demand(&mut self, frame: u64, demand: BTreeMap<AssetId, bool>) {
        // Only the previous and current cuts can change the idle queue.
        for id in self.demand.keys() {
            if !demand.contains_key(id)
                && let Some(mesh) = self.resident.get_mut(id)
            {
                mesh.idle_since = Some(frame);
                self.idle.insert((frame, *id));
            }
        }
        for id in demand.keys() {
            if let Some(mesh) = self.resident.get_mut(id)
                && let Some(since) = mesh.idle_since.take()
            {
                self.idle.remove(&(since, *id));
            }
        }
        self.demand = demand;
    }

    fn trim(&mut self, frame: u64, cfg: StreamingConfig, changes: &mut Vec<(u32, bool)>) {
        let mut released = Vec::new();
        for &(since, id) in &self.idle {
            if self.stats.decoded_bytes <= cfg.hlod_cache_bytes
                && frame.saturating_sub(since) < u64::from(cfg.hlod_cache_idle_frames)
            {
                break;
            }
            // The only place new frame references originate is snapshot(), on
            // this same world thread. Previously published frames can only retire.
            if Arc::strong_count(&self.resident[&id].lease) != 1 {
                continue;
            }
            let mesh = self.resident.remove(&id).unwrap();
            self.stats.decoded_bytes -= mesh.bytes;
            self.stats.evictions += 1;
            changes.extend(self.by_mesh[&id].iter().map(|&i| (i, true)));
            released.push((since, id));
        }
        for entry in released {
            self.idle.remove(&entry);
        }
        self.stats.over_budget_bytes = self
            .stats
            .decoded_bytes
            .saturating_sub(cfg.hlod_cache_bytes);
    }

    fn update(
        &mut self,
        assets: &AssetRegistry,
        frame: u64,
        sync: bool,
        demand: &BTreeMap<AssetId, bool>,
        changes: &mut Vec<(u32, bool)>,
    ) -> Result<()> {
        // Cancel stale work before polling. A cancelled ticket holds its IO
        // permit until the worker has stopped touching its buffer.
        self.pending
            .retain(|id, _| !sync && demand.contains_key(id));
        for (&id, &visible) in demand {
            if let Some(ticket) = self.pending.get_mut(&id) {
                if let Some(result) = ticket.poll() {
                    let ticket = self.pending.remove(&id).unwrap();
                    self.install_mesh(assets, id, result?, changes)?;
                    ticket.receipt().finish("HlodInstalled", frame);
                } else if visible {
                    ticket.promote(u16::MAX);
                }
            }
        }
        let mut file = None;
        for urgent in [true, false] {
            for (&id, &visible) in demand {
                if visible != urgent
                    || self.pending.contains_key(&id)
                    || self.resident.contains_key(&id)
                {
                    continue;
                }
                let chunk = self.chunks[&id];
                if sync {
                    if file.is_none() {
                        file = Some(File::open(self.path.as_ref())?);
                    }
                    let bytes = chunk.read(file.as_mut().unwrap())?;
                    self.install_mesh(assets, id, chunk.decode(id, &bytes)?, changes)?;
                    continue;
                }
                let path = Arc::clone(&self.path);
                let request = IoRequest {
                    frame,
                    generation: self.generation,
                    priority: if visible { u16::MAX } else { 1024 },
                    estimated_bytes: chunk.len.into(),
                };
                let Some(ticket) = self.lane.try_submit(request, move |io| {
                    let bytes =
                        io.read_range(&path, request.generation, chunk.offset, chunk.len as usize)?;
                    let _decode = io.trace().span("IO", "DecodeHlod");
                    chunk.decode(id, &bytes)
                })?
                else {
                    return Ok(());
                };
                self.pending.insert(id, ticket);
            }
        }
        Ok(())
    }
}

pub fn prepare(world: &mut World, assets: &AssetRegistry, frame: u64, sync: bool) -> Result<()> {
    let Some(scene) = world.resource::<StaticScene>() else {
        return Ok(());
    };
    let Some(archive) = scene.archive.as_ref() else {
        return Ok(());
    };
    if archive.chunks.is_empty() {
        return Ok(());
    }
    let cut_version = world
        .representation_index()
        .map(RepresentationIndex::selection_version);
    if cut_version.is_some() && archive.settled_cut == cut_version {
        // Quantized, stationary view: no demand rebuild, no directory scan.
        // Still advance any outstanding idle retirement.
        if archive.idle.is_empty() {
            return Ok(());
        }
        return publish(world, assets, frame, sync, None, cut_version);
    }
    let mut demand = BTreeMap::new();
    if let Some(cut) = world.representation_selection() {
        for (ids, visible) in [(&cut.prewarm, false), (&cut.visible, true)] {
            for &i in ids {
                let page = scene.page(i);
                if page.is_aggregate() {
                    demand.insert(page.mesh, visible);
                }
            }
        }
    }
    if demand.is_empty() && archive.demand.is_empty() && archive.idle.is_empty() {
        return Ok(());
    }
    publish(world, assets, frame, sync, Some(demand), cut_version)
}

/// Offline verification and baking explicitly pin the complete catalog until
/// real-time demand resumes or the world is dropped.
pub fn prepare_for_bake(world: &mut World, assets: &AssetRegistry) -> Result<()> {
    let Some(archive) = world
        .resource::<StaticScene>()
        .and_then(|s| s.archive.as_ref())
    else {
        return Ok(());
    };
    let demand = archive.chunks.keys().map(|&id| (id, true)).collect();
    publish(world, assets, 0, true, Some(demand), None)
}

fn publish(
    world: &mut World,
    assets: &AssetRegistry,
    frame: u64,
    sync: bool,
    demand: Option<BTreeMap<AssetId, bool>>,
    cut_version: Option<u64>,
) -> Result<()> {
    let cfg = world.config();
    let archive = world
        .resource_mut::<StaticScene>()
        .unwrap()
        .archive
        .as_mut()
        .unwrap();
    let mut changes = Vec::new();
    let result = if let Some(demand) = demand {
        let result = archive.update(assets, frame, sync, &demand, &mut changes);
        archive.settled_cut = if result.is_ok()
            && archive.pending.is_empty()
            && demand.keys().all(|id| archive.resident.contains_key(id))
        {
            cut_version
        } else {
            None
        };
        archive.set_demand(frame, demand);
        result
    } else {
        Ok(())
    };
    archive.trim(frame, cfg, &mut changes);
    // If a later chunk failed, previously installed meshes must still agree
    // with the CPU gate. Never disturb GPU confirmations.
    if !changes.is_empty() {
        archive.stats.page_changes += changes.len() as u64;
        if let Some(index) = world.representation_index_mut() {
            index.apply_archive_deltas(changes);
        }
    }
    result
}
