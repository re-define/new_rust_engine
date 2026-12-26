//! Resolve the desired representation after World Partition and before
//! extraction. Promotion is atomic per mesh. No partially loaded tree is drawn.
use super::*;

impl Archive {
    pub(crate) fn cold(&self, page: &StaticPage) -> bool {
        page.is_aggregate() && self.cold.contains_key(&page.mesh)
    }
    fn update(
        &mut self,
        assets: &AssetRegistry,
        frame: u64,
        sync: bool,
        demand: BTreeMap<AssetId, bool>,
    ) -> Result<()> {
        // Drop obsolete speculative tickets. IO permits are held until the
        // worker no longer touches the buffer, even for a cancelled request.
        self.pending
            .retain(|id, _| !sync && demand.contains_key(id));
        for (&id, &visible) in &demand {
            if let Some(ticket) = self.pending.get_mut(&id) {
                if let Some(result) = ticket.poll() {
                    let ticket = self.pending.remove(&id).unwrap();
                    assets.insert_with_id(id, result?);
                    ticket.receipt().finish("HlodInstalled", frame);
                    self.cold.remove(&id);
                } else if visible {
                    ticket.promote(u16::MAX);
                }
            }
        }
        let mut file = None;
        for urgent in [true, false] {
            for (&id, &visible) in &demand {
                if visible != urgent || self.pending.contains_key(&id) {
                    continue;
                }
                let Some(&chunk) = self.cold.get(&id) else {
                    continue;
                };
                if sync {
                    if file.is_none() {
                        file = Some(File::open(self.path.as_ref())?);
                    }
                    let bytes = chunk.read(file.as_mut().unwrap())?;
                    assets.insert_with_id(id, chunk.decode(id, &bytes)?);
                    self.cold.remove(&id);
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
    if archive.cold.is_empty() {
        return Ok(());
    }
    let Some(cut) = world.representation_selection() else {
        return Ok(());
    };
    let mut demand = BTreeMap::new();
    for (ids, visible) in [(&cut.prewarm, false), (&cut.visible, true)] {
        for &i in ids {
            let p = scene.page(i);
            if archive.cold(p) {
                demand.insert(p.mesh, visible);
            }
        }
    }
    world
        .resource_mut::<StaticScene>()
        .unwrap()
        .archive
        .as_mut()
        .unwrap()
        .update(assets, frame, sync, demand)?;

    // Report confirmed-resident representation page IDs back into RepresentationIndex so
    // continuous HLOD cuts hold the previous representation up to `warmup_frames` frames
    // until target pages finish streaming in (preventing pop-in / holes).
    let resident_pages: Vec<u32> = {
        let scene = world.resource::<StaticScene>().unwrap();
        let archive = scene.archive.as_ref().unwrap();
        scene
            .pages()
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (!archive.cold(p)).then_some(i as u32))
            .collect()
    };
    if let Some(index) = world.representation_index_mut() {
        index.report_pages_resident(&resident_pages);
    }
    Ok(())
}
