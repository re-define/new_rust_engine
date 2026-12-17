//! Share deformed BLAS by geometry and uploaded pose, independently of
//! raster page selection. Batch storage can serve a different phase next
//! frame without recompiling the same topology.
use super::*;
use std::collections::BTreeMap;

const INNER: f32 = 14.;
pub(super) const OUTER: f32 = 22.;
const POSES: usize = 16;
const TRIANGLES: usize = 600_000;
type Key = (AssetId, u32);

struct Request {
    key: Key,
    depth: f32,
    count: u32,
    previous: u32,
    mesh: Arc<MeshAsset>,
}
#[derive(Default)]
pub(super) struct Requests {
    entries: HashMap<Key, (f32, u32, u32)>,
}
impl Requests {
    pub fn observe(&mut self, id: AssetId, offset: u32, previous: u32, count: u32, distance: f32) {
        if count == 0 || offset == u32::MAX || !distance.is_finite() || distance >= OUTER {
            return;
        }
        let e = self
            .entries
            .entry((id, offset))
            .or_insert((distance, count, previous));
        e.0 = e.0.min(distance);
    }

    fn select(
        self,
        assets: &AssetRegistry,
        history: &mut HashSet<Key>,
    ) -> BTreeMap<AssetId, Vec<Request>> {
        // The material primitives of one plant share a phase. Move these
        // together so the crown does not separate from its trunk.
        let mut groups = BTreeMap::<u32, Vec<Request>>::new();
        for (key, (depth, count, previous)) in self.entries {
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(key.0)) else {
                continue;
            };
            if mesh.joints.len() != mesh.positions.len()
                || mesh.weights.len() != mesh.positions.len()
                || mesh.indices.is_empty()
            {
                continue;
            }
            groups.entry(key.1).or_default().push(Request {
                key,
                depth,
                count,
                previous,
                mesh,
            });
        }
        let mut ordered = groups
            .into_iter()
            .map(|(off, items)| {
                let d = items.iter().map(|r| r.depth).fold(OUTER, f32::min);
                let priority = if items.iter().any(|r| history.contains(&r.key)) {
                    d - 2.
                } else {
                    d
                };
                (priority, off, d, items)
            })
            .collect::<Vec<_>>();
        ordered.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        history.clear();
        let mut chosen = BTreeMap::<AssetId, Vec<Request>>::new();
        let mut budget = TRIANGLES;
        for (_, _, depth, group) in ordered {
            let cost = group
                .iter()
                .map(|r| r.mesh.indices.len() / 3)
                .sum::<usize>();
            if cost > budget || group.len() + history.len() > POSES {
                continue;
            }
            budget -= cost;
            for mut r in group {
                r.depth = depth;
                history.insert(r.key);
                chosen.entry(r.key.0).or_default().push(r);
            }
        }
        chosen
    }
}

fn strength(depth: f32) -> f32 {
    let u = ((OUTER - depth) / (OUTER - INNER)).clamp(0., 1.);
    u * u * (3. - 2. * u)
}

struct Cached {
    batch: SkinnedBatch,
    used: u64,
    triangles: usize,
}
#[derive(Default)]
pub(super) struct Pool {
    batches: HashMap<Vec<AssetId>, Cached>,
}
impl Pool {
    pub fn retire(
        &mut self,
        dirty: impl Fn(AssetId) -> bool,
        retire: u64,
        deferred: &engine_rhi_vulkan::DeferredDeletionQueue,
    ) {
        for (_, cached) in self
            .batches
            .extract_if(|ids, _| ids.iter().copied().any(&dirty))
        {
            deferred.push(retire, cached.batch);
        }
    }
    pub fn record(
        &mut self,
        ctx: Context<'_>,
        requests: Requests,
        history: &mut HashSet<Key>,
    ) -> Result<HashMap<Key, Blas>> {
        let Context {
            device,
            graph,
            assets,
            input,
            epoch,
            reads,
            stats,
        } = ctx;
        let candidates = requests.select(assets, history);
        // Parts driven by exactly the same set of poses have the same
        // lifetime. Share one skin dispatch and one pair of NV builds.
        let mut groups = BTreeMap::<Vec<u32>, Vec<Request>>::new();
        for mut items in candidates.into_values() {
            items.sort_unstable_by_key(|r| r.key.1);
            let phases = items.iter().map(|r| r.key.1).collect();
            groups.entry(phases).or_default().extend(items);
        }
        let mut result = HashMap::with_capacity(history.len());
        for items in groups.into_values() {
            let poses = items
                .iter()
                .map(|r| Pose {
                    id: r.key.0,
                    mesh: &r.mesh,
                    range: [r.key.1, r.count],
                    previous: r.previous,
                    strength: strength(r.depth),
                })
                .collect::<Vec<_>>();
            let triangles = poses
                .iter()
                .map(|p| p.mesh.indices.len() / 3)
                .sum::<usize>();
            let id = poses.iter().map(|p| p.id).collect::<Vec<_>>();
            let cold = self
                .batches
                .get(&id)
                .is_none_or(|b| !b.batch.matches(&poses));
            if cold {
                self.batches.insert(
                    id.clone(),
                    Cached {
                        batch: SkinnedBatch::new(device, &poses, input.dir)?,
                        used: epoch,
                        triangles,
                    },
                );
                stats[3] += 1;
            }
            let cached = self.batches.get_mut(&id).unwrap();
            cached.used = epoch;
            stats[0] += poses.len() as u32;
            stats[1] += triangles as u32;
            cached
                .batch
                .record(graph, &poses, input.skin, cold, reads, true)?;
            result.extend(
                items
                    .iter()
                    .map(|r| r.key)
                    .zip(cached.batch.resident.addresses()),
            );
        }
        // The slot has already retired. Keep recent allocations only while
        // both a time and a memory bound hold, even after leaving a forest.
        let mut capacity = self.batches.values().map(|b| b.triangles).sum::<usize>();
        if capacity > TRIANGLES * 5 / 4 {
            let mut order = self
                .batches
                .iter()
                .filter(|(_, b)| b.used != epoch)
                .map(|(id, b)| (b.used, id.clone()))
                .collect::<Vec<_>>();
            order.sort_unstable();
            for (_, id) in order {
                if capacity <= TRIANGLES * 5 / 4 {
                    break;
                }
                capacity -= self.batches.remove(&id).unwrap().triangles;
            }
        }
        self.batches
            .retain(|_, b| epoch.saturating_sub(b.used) < 45);
        Ok(result)
    }
}
pub(super) struct Context<'a> {
    pub device: &'a Arc<VulkanDevice>,
    pub graph: &'a mut GpuSystemGraph,
    pub assets: &'a AssetRegistry,
    pub input: &'a RayInput<'a>,
    pub epoch: u64,
    pub reads: &'a mut Vec<vk::Buffer>,
    pub stats: &'a mut [u32; 4],
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wind_bands_and_shared_poses_track_view_distance() {
        let assets = AssetRegistry::new();
        let mut mesh = engine_assets::primitives::unit_cube();
        engine_assets::skin_foliage_mesh(&mut mesh);
        let id = assets.insert_named("leaf", mesh).id;
        let mut requests = Requests::default();
        for i in (0..32).rev() {
            requests.observe(id, i * 12, i * 12 + 384, 12, (i / 2) as f32);
            requests.observe(id, i * 12, i * 12 + 384, 12, 19.);
        }
        requests.observe(id, 4096, 4096, 12, 100.);
        let mut prior = HashSet::new();
        let selected = requests.select(&assets, &mut prior);
        assert_eq!(selected[&id].len(), POSES);
        assert!(selected[&id].iter().all(|r| r.previous == r.key.1 + 384));
        assert_eq!(selected[&id][0].depth, 0.);
        assert!(!prior.contains(&(id, 4096)));
        assert!(prior.contains(&(id, 12)));
        assert_eq!(strength(INNER), 1.);
        assert_eq!(strength(OUTER), 0.);
        assert_eq!(strength((OUTER + INNER) * 0.5), 0.5);
        assert!(Requests::default().select(&assets, &mut prior).is_empty() && prior.is_empty());
    }
}
