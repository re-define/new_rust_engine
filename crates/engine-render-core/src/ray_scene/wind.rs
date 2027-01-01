//! Shared wind range, placement and palette selection for both ray backends.
use super::surfaces::Blas;
use crate::RenderItem;
use engine_assets::GeometryMode;
use engine_core::AssetId;
use glam::Vec3;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(super) type WindMap = HashMap<(AssetId, u32), Blas>;

const WIND_INNER_M: f32 = 14.0;
const WIND_OUTER_M: f32 = 22.0;

/// Tall plants can sway by many pixels well beyond the ground cover range.
/// Their raster skeleton has full strength on every resident instance. Retain
/// the actual distance for scheduling, independently of the skinning strength.
#[derive(Clone, Copy)]
pub(super) struct WindRange {
    distance_sq: f32,
    pub(super) full: bool,
}

impl WindRange {
    pub(super) fn for_item(item: RenderItem<'_>, pivot: Vec3, uploaded: usize) -> Option<Self> {
        let geometry = item.geometry();
        let skin = item.skin();
        if !geometry.wind
            || geometry.policy.mode == GeometryMode::Traditional
            || skin.count == 0
            || skin.offset.checked_add(skin.count)? as usize > uploaded
        {
            return None;
        }
        Self::for_instance(
            pivot,
            crate::snapshot::wind_center_height(item),
            item.bounds().radius,
        )
    }

    pub(super) fn for_instance(pivot: Vec3, center_above_root: f32, radius: f32) -> Option<Self> {
        let top = center_above_root + radius;
        let full = crate::snapshot::tall_wind(center_above_root);
        let lo = pivot.y + (center_above_root - radius).min(0.);
        let hi = pivot.y + top.max(0.);
        let dy = 0.0f32.clamp(lo, hi);
        let distance_sq = Vec3::new(pivot.x, dy, pivot.z).length_squared();
        (full || distance_sq < WIND_OUTER_M * WIND_OUTER_M).then_some(Self { distance_sq, full })
    }

    pub(super) fn merge(&mut self, other: Self) {
        self.distance_sq = self.distance_sq.min(other.distance_sq);
        self.full |= other.full;
    }

    pub(super) fn strength(self) -> f32 {
        if self.full {
            1.0
        } else {
            let distance = self.distance_sq.sqrt();
            let u = ((WIND_OUTER_M - distance) / (WIND_OUTER_M - WIND_INNER_M)).clamp(0., 1.);
            u * u * (3. - 2. * u)
        }
    }
}

pub(super) struct WindPose<T> {
    pub id: AssetId,
    pub offset: u32,
    pub previous: u32,
    pub count: u32,
    pub range: WindRange,
    pub asset: T,
    cost: usize,
}

/// Admit complete phase groups with hysteresis. Strength belongs to each
/// mesh/phase pair so a nearby grass tuft cannot change a distant tree's pose.
#[derive(Default)]
pub(super) struct WindRequests {
    entries: HashMap<(AssetId, u32), (WindRange, u32, u32)>,
}

impl WindRequests {
    pub(super) fn observe(
        &mut self,
        id: AssetId,
        offset: u32,
        previous: u32,
        count: u32,
        range: WindRange,
    ) {
        debug_assert!(count > 0 && offset != u32::MAX && range.distance_sq.is_finite());
        self.entries
            .entry((id, offset))
            .and_modify(|e| e.0.merge(range))
            .or_insert((range, count, previous));
    }

    /// The caller supplies an upper bound in its own units (clusters or
    /// skinned vertices). Never let independent map order split a phase.
    pub(super) fn select<T>(
        self,
        history: &mut HashSet<(AssetId, u32)>,
        (pose_budget, mut remaining): (usize, usize),
        mut resolve: impl FnMut(AssetId, bool) -> Option<(T, usize)>,
    ) -> Vec<WindPose<T>> {
        let mut groups = BTreeMap::<u32, Vec<WindPose<T>>>::new();
        for ((id, offset), (range, count, previous)) in self.entries {
            let Some((asset, cost)) = resolve(id, range.full) else {
                continue;
            };
            groups.entry(offset).or_default().push(WindPose {
                id,
                offset,
                previous,
                count,
                range,
                asset,
                cost,
            });
        }
        let mut ordered: Vec<_> = groups
            .into_iter()
            .map(|(off, items)| {
                let d = items
                    .iter()
                    .map(|r| r.range.distance_sq)
                    .fold(f32::INFINITY, f32::min)
                    .sqrt();
                let prio = if items.iter().any(|r| history.contains(&(r.id, off))) {
                    d - 2.0
                } else {
                    d
                };
                (prio, off, items)
            })
            .collect();
        ordered.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        history.clear();
        let mut chosen = Vec::new();
        for (_, off, mut items) in ordered {
            let cost = items.iter().fold(0usize, |n, r| n.saturating_add(r.cost));
            if cost > remaining || chosen.len() + items.len() > pose_budget {
                continue;
            }
            remaining -= cost;
            items.sort_unstable_by_key(|r| r.id.0);
            history.extend(items.iter().map(|r| (r.id, off)));
            chosen.extend(items);
        }
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ground_cover_fades_even_when_assets_share_a_phase() {
        let tree = |x| WindRange::for_instance(Vec3::X * x, 7., 8.).unwrap();
        for x in [0., 14., 18., 22., 55., 175.] {
            assert_eq!(tree(x).strength(), 1.);
        }
        let ground = |x| WindRange::for_instance(Vec3::X * x, 0., 11.);
        for x in [0., 14.] {
            assert_eq!(ground(x).unwrap().strength(), 1.);
        }
        for x in [22., 27.] {
            assert!(ground(x).is_none());
        }
        let grass = ground(18.).unwrap();
        assert!((grass.strength() - 0.5).abs() < 1e-6);
        for (a, b) in [(grass, tree(55.)), (tree(55.), grass)] {
            let mut requests = WindRequests::default();
            requests.observe(AssetId(1), 0, 12, 12, a);
            requests.observe(AssetId(1), 0, 12, 12, b);
            requests.observe(AssetId(2), 0, 12, 12, grass);
            assert_eq!(requests.entries[&(AssetId(1), 0)].0.strength(), 1.);
            assert_eq!(
                requests.entries[&(AssetId(2), 0)].0.strength(),
                grass.strength()
            );
        }
    }

    #[test]
    fn budget_admits_complete_phases_and_hysteresis_cannot_overdraw() {
        let choose = |cap, distances: [f32; 2], history: &mut HashSet<_>| {
            let mut requests = WindRequests::default();
            for (i, distance) in distances.into_iter().enumerate() {
                let range = WindRange::for_instance(Vec3::X * distance, 6., 7.).unwrap();
                for id in [AssetId(2), AssetId(1)] {
                    requests.observe(id, i as u32 * 12, 24 + i as u32 * 12, 12, range);
                }
            }
            requests
                .select(history, cap, |id, _| Some((id, id.0 as usize)))
                .into_iter()
                .map(|p| (p.id.0, p.offset))
                .collect::<Vec<_>>()
        };
        let mut history = HashSet::new();
        assert_eq!(choose((4, 5), [40., 39.], &mut history), [(1, 12), (2, 12)]);
        assert_eq!(choose((2, 6), [38., 39.], &mut history), [(1, 12), (2, 12)]);
        assert_eq!(choose((2, 6), [36., 39.], &mut history), [(1, 0), (2, 0)]);
        assert!(choose((1, 6), [36., 39.], &mut history).is_empty());
        assert!(history.is_empty());
        assert!(choose((4, 2), [36., 39.], &mut history).is_empty());
    }
}
