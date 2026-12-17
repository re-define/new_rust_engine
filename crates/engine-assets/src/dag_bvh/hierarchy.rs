//! A bounded eight-way hierarchy over cuts. Visibility uses a tight box,
//! LOD selection uses nested spheres shared with the replacement clusters.
use super::{GpuBvhNode, GpuClusterGroup, MAX_BVH_FANOUT, merge_spheres};
use glam::Vec3;
use std::collections::BTreeMap;

type BoxMask = ([f32; 3], [f32; 3], u32);

#[derive(Clone, Copy)]
struct Bounds {
    lo: Vec3,
    hi: Vec3,
}

impl Bounds {
    const EMPTY: Self = Self {
        lo: Vec3::INFINITY,
        hi: Vec3::NEG_INFINITY,
    };

    fn include(self, c: [f32; 3], e: [f32; 3]) -> Self {
        let p = Vec3::from(c);
        let r = Vec3::from(e);
        Self {
            lo: self.lo.min(p - r),
            hi: self.hi.max(p + r),
        }
    }

    fn area(self) -> f64 {
        let d = (self.hi - self.lo).as_dvec3();
        d.x * d.y + d.x * d.z + d.y * d.z
    }

    fn center_extent(self) -> (Vec3, Vec3) {
        let c = (self.lo + self.hi) * 0.5;
        (c, (self.hi - c).max(c - self.lo))
    }
}

// Evaluate contiguous splits on each of the three axes. The fixed slot
// capacity gives the same worst-case depth as a full, balanced BVH8.
fn split(
    ids: &mut [usize],
    boxes: &[BoxMask],
    slots: usize,
    capacity: usize,
    sizes: &mut Vec<usize>,
) {
    if slots == 1 {
        sizes.push(ids.len());
        return;
    }
    let n = ids.len();
    let l = slots / 2;
    let r = slots - l;
    let lo = l.max(n.saturating_sub(r * capacity));
    let hi = (l * capacity).min(n - r);
    let mut suffix = vec![0.; n];
    let mut best = (f64::INFINITY, usize::MAX, 0, lo);
    let sort = |order: &mut [usize], axis: usize| {
        order.sort_unstable_by(|&i, &j| {
            boxes[i].0[axis]
                .total_cmp(&boxes[j].0[axis])
                .then(i.cmp(&j))
        })
    };
    for axis in 0..3 {
        sort(ids, axis);
        let mut b = Bounds::EMPTY;
        for k in (lo..n).rev() {
            let (c, e, _) = boxes[ids[k]];
            b = b.include(c, e);
            suffix[k] = b.area() * (n - k) as f64;
        }
        b = Bounds::EMPTY;
        for k in 1..=hi {
            let (c, e, _) = boxes[ids[k - 1]];
            b = b.include(c, e);
            if k >= lo {
                let candidate = (
                    b.area() * k as f64 + suffix[k],
                    (k * slots).abs_diff(n * l),
                    axis,
                    k,
                );
                if candidate < best {
                    best = candidate;
                }
            }
        }
    }
    let (_, _, axis, k) = best;
    if axis != 2 {
        sort(ids, axis);
    }
    let (a, b) = ids.split_at_mut(k);
    split(a, boxes, l, capacity, sizes);
    split(b, boxes, r, capacity, sizes);
}

// Each ordinary job has eight lanes. Replace small interior children by
// their children when they fit in otherwise idle lanes. The high byte
// also lets a 64-lane expanded job reject non-existent grandchildren.
fn frontier(children: &[GpuBvhNode]) -> u32 {
    let mut remaining = MAX_BVH_FANOUT - children.len();
    let mut active = 0;
    let mut expand = 0;
    for width in 1..=MAX_BVH_FANOUT {
        for (i, n) in children.iter().enumerate() {
            if n.child_count as usize != width {
                continue;
            }
            active |= 1 << i;
            if width - 1 <= remaining {
                remaining -= width - 1;
                expand |= 1 << i;
            }
        }
    }
    let mut starts = 0;
    let mut lanes = 0;
    for (i, n) in children.iter().enumerate() {
        starts |= 1 << lanes;
        lanes += if expand & (1 << i) != 0 {
            n.child_count
        } else {
            1
        };
    }
    debug_assert!(lanes <= 8);
    starts | (((1 << lanes) - 1) << 8) | (expand << 16) | (active << 24)
}

struct Builder<'a> {
    groups: &'a [GpuClusterGroup],
    boxes: &'a [BoxMask],
    lod: &'a [u32],
    nodes: Vec<GpuBvhNode>,
    depth: u32,
}

impl Builder<'_> {
    fn partition(&self, ids: &mut [usize], level: u32) -> Vec<usize> {
        if ids.len() <= MAX_BVH_FANOUT {
            return vec![1; ids.len()];
        }
        if level == 0 {
            // Isolate unbounded root errors from refinable cuts. Do not
            // force an extra layer for a single homogeneous LOD band.
            let mut bands = BTreeMap::<u32, Vec<usize>>::new();
            for &i in ids.iter() {
                let key = if self.groups[i].parent_error.is_infinite() {
                    MAX_BVH_FANOUT as u32 - 1
                } else {
                    self.lod[i].min(MAX_BVH_FANOUT as u32 - 2)
                };
                bands.entry(key).or_default().push(i);
            }
            if bands.len() > 1 {
                let mut offset = 0;
                return bands
                    .into_values()
                    .map(|band| {
                        ids[offset..offset + band.len()].copy_from_slice(&band);
                        offset += band.len();
                        band.len()
                    })
                    .collect();
            }
        }
        let mut capacity = 1;
        while capacity * MAX_BVH_FANOUT < ids.len() {
            capacity *= MAX_BVH_FANOUT;
        }
        let mut sizes = Vec::with_capacity(MAX_BVH_FANOUT);
        split(ids, self.boxes, MAX_BVH_FANOUT, capacity, &mut sizes);
        sizes
    }

    fn emit(&mut self, index: usize, ids: &mut [usize], level: u32) {
        self.depth = self.depth.max(level + 1);
        if let &[i] = &*ids {
            let g = self.groups[i];
            let (center, extent, bone_mask) = self.boxes[i];
            self.nodes[index] = GpuBvhNode {
                bounds_sphere: Vec3::from(center)
                    .extend(Vec3::from(extent).length())
                    .to_array(),
                lod_sphere: g.bounds_sphere,
                box_center: center,
                box_extent: extent,
                max_error: g.parent_error,
                bone_mask,
                first_child_or_group: i as u32,
                child_count: 0,
                level,
                frontier: 0,
            };
            return;
        }
        let sizes = self.partition(ids, level);
        let first = self.nodes.len();
        let count = sizes.len();
        self.nodes.resize(first + count, GpuBvhNode::default());
        let mut offset = 0;
        for (i, n) in sizes.into_iter().enumerate() {
            self.emit(first + i, &mut ids[offset..offset + n], level + 1);
            offset += n;
        }
        let children = &self.nodes[first..first + count];
        let mut aabb = Bounds::EMPTY;
        let mut lod = [0.; 4];
        let mut bones = 0;
        let mut error = 0f32;
        for c in children {
            aabb = aabb.include(c.box_center, c.box_extent);
            bones |= c.bone_mask;
            error = error.max(c.max_error);
            lod = merge_spheres(lod, c.lod_sphere);
        }
        let (center, extent) = aabb.center_extent();
        self.nodes[index] = GpuBvhNode {
            bounds_sphere: center.extend(extent.length()).to_array(),
            lod_sphere: lod,
            box_center: center.to_array(),
            box_extent: extent.to_array(),
            max_error: error,
            bone_mask: bones,
            first_child_or_group: first as u32,
            child_count: count as u32,
            level,
            frontier: frontier(children),
        };
    }
}

pub(super) fn build_bvh8(
    groups: &[GpuClusterGroup],
    boxes: &[BoxMask],
    lod: &[u32],
) -> (Vec<GpuBvhNode>, u32) {
    if groups.is_empty() {
        return (Vec::new(), 0);
    }
    let mut builder = Builder {
        groups,
        boxes,
        lod,
        nodes: vec![GpuBvhNode::default()],
        depth: 0,
    };
    builder.emit(0, &mut (0..groups.len()).collect::<Vec<_>>(), 0);
    (builder.nodes, builder.depth)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(boxes: &[BoxMask], levels: &[u32]) -> (Vec<GpuBvhNode>, u32) {
        let groups: Vec<_> = boxes
            .iter()
            .zip(levels)
            .map(|(&(c, e, _), &level)| GpuClusterGroup {
                bounds_sphere: Vec3::from(c)
                    .extend(Vec3::from(e).length() * 1.25)
                    .to_array(),
                parent_error: if level > 5 {
                    f32::INFINITY
                } else {
                    (level + 1) as f32
                },
                ..Default::default()
            })
            .collect();
        build_bvh8(&groups, boxes, levels)
    }

    #[test]
    fn area_partition_separates_layers_on_a_short_axis() {
        // Wide panels overlap along X. Splitting at the longest center axis
        // keeps covering both walls, even though those walls never touch.
        let bounds: Vec<_> = (0..32)
            .map(|i| ([i as f32, (i % 2) as f32 * 5., 0.], [25., 0.1, 0.1], 0))
            .collect();
        let (nodes, _) = scene(&bounds, &[0; 32]);
        for n in &nodes[1..=8] {
            assert!(n.box_extent[1] < 0.11);
        }
    }

    fn walk(nodes: &[GpuBvhNode], i: usize, mode: u32, seen: &mut [u8]) {
        let node = nodes[i];
        if node.child_count == 0 {
            seen[node.first_child_or_group as usize] += 1;
            return;
        }
        let mask = node.frontier;
        let mut active = 0;
        for ordinal in 0..if mode == 2 { 64 } else { 8 } {
            let mut lane = ordinal % 8;
            let mut local = lane;
            let mut deep = mode == 2;
            if deep {
                lane = ordinal / 8;
                if mask & (1 << (24 + lane)) == 0 && local > 0 {
                    continue;
                }
            } else if mode == 1 && mask & 0xff0000 != 0 {
                if mask & (1 << (8 + lane)) == 0 {
                    continue;
                }
                let starts = mask & ((2 << lane) - 1);
                lane = starts.count_ones() - 1;
                local -= starts.ilog2();
                deep = mask & (1 << (16 + lane)) != 0;
            }
            if lane >= node.child_count {
                continue;
            }
            let mut j = (node.first_child_or_group + lane) as usize;
            if deep {
                let child = nodes[j];
                if local >= child.child_count.max(1) {
                    continue;
                }
                if child.child_count != 0 {
                    j = (child.first_child_or_group + local) as usize;
                }
            }
            walk(nodes, j, mode, seen);
            active += 1;
        }
        assert!(active > 0);
    }

    #[test]
    fn all_frontiers_preserve_the_same_cut_and_nested_bounds() {
        let mut compact = 0;
        for n in [1, 2, 7, 8, 9, 13, 17, 59, 64, 65, 83, 411, 513, 4000] {
            let mut bounds = Vec::new();
            let mut levels = Vec::new();
            for i in 0..n {
                bounds.push((
                    [(i % 23) as f32, (i % 17) as f32, (i % 29) as f32],
                    [0.1, 0.2, 1.],
                    1 << (i % 16),
                ));
                levels.push(i % 7);
            }
            let (nodes, depth) = scene(&bounds, &levels);
            assert!(depth <= 8);
            for node in &nodes {
                assert!(node.level < depth && node.child_count <= 8);
                if node.child_count == 0 {
                    continue;
                }
                compact += usize::from(node.frontier & 0xff0000 != 0);
                let start = node.first_child_or_group as usize;
                for child in &nodes[start..start + node.child_count as usize] {
                    assert_eq!(node.level + 1, child.level);
                    assert_eq!(node.bone_mask & child.bone_mask, child.bone_mask);
                    assert!(node.max_error >= child.max_error);
                    let center = |s: [f32; 4]| Vec3::from_slice(&s);
                    let distance = center(node.lod_sphere).distance(center(child.lod_sphere));
                    assert!(distance + child.lod_sphere[3] <= node.lod_sphere[3] + 1e-4);
                    let c = Vec3::from(node.box_center);
                    let radius = Vec3::from(node.box_extent);
                    assert!(
                        ((Vec3::from(child.box_center) - c).abs() + Vec3::from(child.box_extent))
                            .cmple(radius + Vec3::splat(1e-5))
                            .all()
                    );
                }
            }
            for mode in 0..3 {
                let mut seen = vec![0; n as usize];
                walk(&nodes, 0, mode, &mut seen);
                assert!(
                    seen.iter().all(|&count| count == 1),
                    "{n} groups mode {mode}"
                );
            }
        }
        assert!(compact > 0);
    }
}
