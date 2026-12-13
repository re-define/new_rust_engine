//! One derived bound per live geometry asset. Instance rows refer to a slot
//! on the game thread. Published snapshots contain only the computed values.
use super::*;
use engine_assets::NaniteAssemblyAsset;
use engine_core::UntypedAssetRef;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum Source {
    Mesh(AssetId),
    Assembly(AssetId),
}

impl Source {
    pub fn new(mesh: AssetId, assembly: AssetId) -> Option<Self> {
        if mesh.is_valid() {
            Some(Self::Mesh(mesh))
        } else {
            assembly.is_valid().then_some(Self::Assembly(assembly))
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct LocalBounds {
    pub center: [f32; 3],
    pub radius: f32,
    pub has_joints: bool,
}

struct Entry {
    source: Source,
    users: usize,
    local: Option<LocalBounds>,
    parts: Vec<AssetId>,
    refreshed: u64,
}
impl Entry {
    fn load(source: Source, assets: &AssetRegistry, refreshed: u64) -> Self {
        let mut parts = Vec::new();
        let local =
            match source {
                Source::Mesh(id) => {
                    assets
                        .get(AssetHandle::<MeshAsset>::new(id))
                        .map(|m| LocalBounds {
                            center: m.bounds_center,
                            radius: m.bounds_radius,
                            has_joints: !m.joints.is_empty(),
                        })
                }
                Source::Assembly(id) => assets
                    .get(AssetHandle::<NaniteAssemblyAsset>::new(id))
                    .map(|asm| {
                        parts.extend(asm.parts.iter().map(|p| p.mesh.id));
                        assembly_bounds(&asm, assets)
                    }),
            };
        Self {
            source,
            users: 1,
            local,
            parts,
            refreshed,
        }
    }
}

fn assembly_bounds(asm: &NaniteAssemblyAsset, assets: &AssetRegistry) -> LocalBounds {
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    // Even a rigid part may inherit a moving parent bone.
    let mut any_joints = asm.placements.iter().any(|p| p.bone_index != u32::MAX);
    let mut part_spheres: Vec<([f32; 3], f32)> = Vec::with_capacity(asm.parts.len());
    for part in &asm.parts {
        if let Some(pm) = assets.get(part.mesh) {
            if !pm.joints.is_empty() {
                any_joints = true;
            }
            part_spheres.push((pm.bounds_center, pm.bounds_radius));
        } else {
            part_spheres.push(([0.0; 3], 1.0));
        }
    }
    for pl in &asm.placements {
        if let Some(&(pc, pr)) = part_spheres.get(pl.part_index as usize) {
            let c = pl.local_transform.transform_point3(Vec3::from_array(pc));
            let sx = pl.local_transform.x_axis.truncate().length();
            let sy = pl.local_transform.y_axis.truncate().length();
            let sz = pl.local_transform.z_axis.truncate().length();
            let r = pr * sx.max(sy).max(sz).max(0.01);
            bmin = bmin.min(c - Vec3::splat(r));
            bmax = bmax.max(c + Vec3::splat(r));
        }
    }
    let (bc, br) = if bmax.x >= bmin.x {
        let c = 0.5 * (bmin + bmax);
        let r = (0.5 * (bmax - bmin)).length().max(asm.bounds_radius);
        (c.to_array(), r)
    } else {
        (
            [0.0, asm.bounds_radius * 0.5, 0.0],
            asm.bounds_radius.max(1.0),
        )
    };

    LocalBounds {
        center: bc,
        radius: br,
        has_joints: any_joints,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BoundsSlot(std::num::NonZeroUsize);
impl BoundsSlot {
    fn index(self) -> usize {
        self.0.get() - 1
    }
}

#[derive(Default)]
pub(super) struct BoundsPool {
    by_key: HashMap<Source, BoundsSlot>,
    rows: Vec<Entry>,
    free: Vec<BoundsSlot>,
    epoch: u64,
    reset: bool,
}

impl BoundsPool {
    /// Publication and removal of a binding touch the index. The per-frame
    /// projection follows an integer slot even for a moving or skinned instance.
    pub fn rebind(
        &mut self,
        old: Option<BoundsSlot>,
        next: Option<Source>,
        assets: &AssetRegistry,
    ) -> Option<BoundsSlot> {
        if let Some(slot) = old {
            let row = &mut self.rows[slot.index()];
            if Some(row.source) == next {
                return old;
            }
            row.users -= 1;
            if row.users == 0 {
                self.by_key.remove(&row.source);
                row.parts = Vec::new();
                self.free.push(slot);
            }
        }
        let source = next?;
        if let Some(&slot) = self.by_key.get(&source) {
            self.rows[slot.index()].users += 1;
            return Some(slot);
        }
        let entry = Entry::load(source, assets, 0);
        let slot = if let Some(slot) = self.free.pop() {
            self.rows[slot.index()] = entry;
            slot
        } else {
            self.rows.push(entry);
            BoundsSlot(std::num::NonZeroUsize::new(self.rows.len()).unwrap())
        };
        self.by_key.insert(source, slot);
        Some(slot)
    }

    pub fn get(&self, slot: BoundsSlot) -> (Source, Option<LocalBounds>, bool) {
        let row = &self.rows[slot.index()];
        debug_assert_ne!(row.users, 0);
        (
            row.source,
            row.local,
            !self.reset && row.refreshed != self.epoch,
        )
    }

    pub fn begin_frame(
        &mut self,
        assets: &AssetRegistry,
        changes: Option<&[UntypedAssetRef]>,
        reset: bool,
        mut dirty: impl FnMut(Source),
    ) {
        self.epoch += 1;
        self.reset = reset;
        if self.by_key.is_empty() {
            return;
        }
        let updated = changes.map(|list| {
            list.iter()
                .filter_map(|asset| {
                    if asset.cast::<MeshAsset>().is_some() {
                        Some(Source::Mesh(asset.id))
                    } else if asset.cast::<NaniteAssemblyAsset>().is_some() {
                        Some(Source::Assembly(asset.id))
                    } else {
                        None
                    }
                })
                .collect::<HashSet<_>>()
        });
        if updated.as_ref().is_some_and(HashSet::is_empty) {
            return;
        }
        for &slot in self.by_key.values() {
            let row = &mut self.rows[slot.index()];
            if updated.as_ref().is_none_or(|set| {
                set.contains(&row.source)
                    || row.parts.iter().any(|&id| set.contains(&Source::Mesh(id)))
            }) {
                dirty(row.source);
                *row = Entry {
                    users: row.users,
                    ..Entry::load(row.source, assets, self.epoch)
                };
            }
        }
    }
}

#[test]
fn common_bounds_keep_their_slot_until_the_last_binding_exits() {
    let assets = AssetRegistry::new();
    let mut pool = BoundsPool::default();
    pool.begin_frame(&assets, Some(&[]), false, |_| unreachable!());
    let key = Source::Mesh(
        assets
            .insert_named("constant", engine_assets::primitives::unit_cube())
            .id,
    );
    let a = pool.rebind(None, Some(key), &assets);
    let mut b = pool.rebind(None, Some(key), &assets);
    assert_eq!(a, b);
    for id in 1..513 {
        b = pool.rebind(b, Some(Source::Mesh(AssetId(id))), &assets);
        assert_eq!(pool.by_key.len(), 2);
        assert_eq!(pool.rows.len(), 2);
        assert_eq!(pool.get(a.unwrap()).0, key);
        assert!(pool.get(a.unwrap()).1.is_some());
        assert!(pool.get(b.unwrap()).1.is_none());
    }
    let b = pool.rebind(b, Some(key), &assets);
    assert_eq!(a, b);
    pool.rebind(a, None, &assets);
    assert_eq!(pool.by_key.len(), 1);
    pool.rebind(b, None, &assets);
    assert!(pool.by_key.is_empty());
    assert_eq!(pool.free.len(), 2);
}
