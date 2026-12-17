//! Constrained partitions of the triangle dual graph and of the cluster graph.
//! The first pass also has a hard, non-additive limit on unique vertex indices.
//! The second pass balances whole clusters and minimizes the weighted cut.
use super::{
    BoundedTriangles, MAX_MESHLET_TRIS, MAX_MESHLET_VERTS, TempCluster, cluster_bounds, morton3d,
};
use glam::Vec3;
use std::cmp::Reverse;
use std::collections::HashMap;

#[derive(Default)]
struct Edges(Vec<(u64, usize)>);

impl Edges {
    fn add(&mut self, [a, b, c]: [u32; 3], owner: usize) {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            if u != v {
                self.0
                    .push(((u64::from(u.min(v)) << 32) | u64::from(u.max(v)), owner));
            }
        }
    }

    fn connect(mut self, mut link: impl FnMut(usize, usize)) {
        self.0.sort_unstable();
        self.0.dedup();
        for owners in self.0.chunk_by(|a, b| a.0 == b.0) {
            // Bound work on non-manifold input. Connecting consecutive
            // owners keeps the component without a quadratic clique.
            for pair in owners.windows(2) {
                link(pair[0].1, pair[1].1);
            }
        }
    }
}

fn ordering(centers: &[Vec3]) -> Vec<usize> {
    let lo = centers.iter().copied().fold(Vec3::INFINITY, Vec3::min);
    let hi = centers.iter().copied().fold(Vec3::NEG_INFINITY, Vec3::max);
    let inv = (hi - lo).max(Vec3::splat(1e-6)).recip();
    let mut order: Vec<_> = (0..centers.len()).collect();
    order.sort_by_cached_key(|&i| morton3d(centers[i], lo, inv));
    order
}

pub(super) fn build_meshlets_from_tris(
    positions: &[[f32; 3]],
    tris: &[[u32; 3]],
) -> Vec<BoundedTriangles> {
    // Dense slots are local to this patch, even when reducing a small
    // parent cut from a mesh with millions of source vertices.
    let mut slots = HashMap::with_capacity(tris.len());
    let mut edges = Edges(Vec::with_capacity(tris.len() * 3));
    let mut centers = Vec::with_capacity(tris.len());
    let mut indices = Vec::with_capacity(tris.len());
    for (i, &t) in tris.iter().enumerate() {
        let [p, q, r] = t.map(|v| Vec3::from(positions[v as usize]));
        centers.push((p + q + r) / 3.);
        indices.push(t.map(|v| {
            let next = slots.len();
            *slots.entry(v).or_insert(next)
        }));
        edges.add(t, i);
    }
    let order = ordering(&centers);
    let mut adj = vec![Vec::new(); tris.len()];
    edges.connect(|a, b| {
        adj[a].push(b);
        adj[b].push(a);
    });
    let mut stamp = vec![0usize; slots.len()];
    let mut taken = vec![false; tris.len()];
    let mut links = vec![0u32; tris.len()];
    let mut out = Vec::new();
    let mut cursor = 0;
    let mut frontier = Vec::new();
    while cursor < order.len() {
        let seed = order[cursor];
        let epoch = out.len() + 1;
        let mut part = Vec::with_capacity(MAX_MESHLET_TRIS.min(tris.len()));
        let mut verts = Vec::with_capacity(MAX_MESHLET_VERTS);
        let mut next = seed;
        loop {
            taken[next] = true;
            let t = tris[next];
            part.push(t);
            for (s, v) in indices[next].into_iter().zip(t) {
                if stamp[s] != epoch {
                    stamp[s] = epoch;
                    verts.push(v);
                }
            }
            while cursor < order.len() && taken[order[cursor]] {
                cursor += 1;
            }
            if part.len() == MAX_MESHLET_TRIS || cursor == order.len() {
                break;
            }
            for &nb in &adj[next] {
                if !taken[nb] {
                    if links[nb] == 0 {
                        frontier.push(nb);
                    }
                    links[nb] += 1;
                }
            }
            // Minimize the cut and vertex duplication. Bias ties toward
            // compact patches. Keep winding and authored seam indices intact.
            let remaining = MAX_MESHLET_VERTS - verts.len();
            let cost = |i: usize| indices[i].iter().filter(|&&v| stamp[v] != epoch).count();
            let best = frontier
                .iter()
                .enumerate()
                .filter_map(|(slot, &i)| {
                    let added = cost(i);
                    (added <= remaining).then(|| {
                        let distance = centers[i].distance_squared(centers[seed]).to_bits();
                        (
                            (links[i], Reverse(added), Reverse(distance), Reverse(i)),
                            slot,
                        )
                    })
                })
                .max();
            if let Some((_, slot)) = best {
                next = frontier.swap_remove(slot);
            } else if cost(order[cursor]) <= remaining {
                // Move to a nearby disconnected island (for example leaves).
                next = order[cursor];
            } else {
                break;
            }
        }
        for i in frontier.drain(..) {
            links[i] = 0;
        }
        let (sphere, center, extent) = cluster_bounds(verts.into_iter().map(|v| {
            let p = Vec3::from(positions[v as usize]);
            (p, p)
        }));
        out.push((part, sphere, center, extent));
    }
    out
}

type Graph = Vec<Vec<(usize, i32)>>;

fn gain(graph: &Graph, side: &[i8], i: usize) -> i32 {
    graph[i]
        .iter()
        .map(|&(j, w)| -i32::from(side[i] * side[j]) * w)
        .sum()
}

// Start from contiguous regions and exchange boundary nodes only when the
// weighted cut decreases. Opposite moves preserve the target number of groups.
fn bisect(
    ids: &mut [usize],
    graph: &Graph,
    side: &mut [i8],
    limit: usize,
    visit: &mut impl FnMut(&[usize]),
) {
    let parts = ids.len().div_ceil(limit);
    if parts <= 1 {
        visit(ids);
        return;
    }
    let split = ids.len() * (parts / 2) / parts;
    let (left, right) = ids.split_at_mut(split);
    for &i in left.iter() {
        side[i] = -1;
    }
    for &i in right.iter() {
        side[i] = 1;
    }
    for _ in 0..4 {
        let candidates = |set: &[usize]| {
            let mut list = Vec::new();
            for (slot, &i) in set.iter().enumerate() {
                let score = gain(graph, side, i);
                if score >= 0 || graph[i].iter().any(|&(j, _)| side[j] == -side[i]) {
                    list.push((Reverse(score), slot));
                }
            }
            list.sort_unstable();
            list
        };
        let a = candidates(left);
        let b = candidates(right);
        let mut changed = false;
        for (_, l) in a {
            let i = left[l];
            let gi = gain(graph, side, i);
            for &(_, r) in b.iter().take(12) {
                let j = right[r];
                let shared: i32 = graph[i]
                    .iter()
                    .filter_map(|&(k, w)| (k == j).then_some(w))
                    .sum();
                if gi + gain(graph, side, j) > 2 * shared {
                    std::mem::swap(&mut left[l], &mut right[r]);
                    side[i] = 1;
                    side[j] = -1;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    for &i in left.iter().chain(right.iter()) {
        side[i] = 0;
    }
    bisect(left, graph, side, limit, visit);
    bisect(right, graph, side, limit, visit);
}

pub(super) fn group_tri_clusters(
    clusters: &[TempCluster],
    ids: &[usize],
    welded: &[u32],
    limit: usize,
) -> Vec<Vec<usize>> {
    if ids.len() <= limit {
        return vec![ids.to_vec()];
    }
    let mut edges = Edges::default();
    let mut centers = Vec::with_capacity(ids.len());
    for (i, &id) in ids.iter().enumerate() {
        let c = &clusters[id];
        centers.push(Vec3::from(c.box_center));
        for &t in &c.tris {
            edges.add(t.map(|v| welded.get(v as usize).copied().unwrap_or(v)), i);
        }
    }
    let mut order = ordering(&centers);
    let mut graph = vec![Vec::new(); ids.len()];
    let mut link = |a: usize, b: usize, w| {
        graph[a].push((b, w));
        graph[b].push((a, w));
    };
    for pair in order.windows(2) {
        link(pair[0], pair[1], 1);
    }
    edges.connect(|a, b| {
        // Crossing a former group boundary frees old seams for the next
        // reduction. Siblings already share the same error and LOD sphere.
        let parent = clusters[ids[a]].child_group_idx;
        let siblings = parent.is_some() && parent == clusters[ids[b]].child_group_idx;
        link(a, b, if siblings { 12 } else { 16 });
    });
    let mut groups = Vec::with_capacity(ids.len().div_ceil(limit));
    bisect(
        &mut order,
        &graph,
        &mut vec![0; ids.len()],
        limit,
        &mut |part| {
            groups.push(part.iter().map(|&i| ids[i]).collect());
        },
    );
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_authored_face_survives_even_on_nonmanifold_and_disconnected_islands() {
        let mut p = vec![[0., 0., 0.], [1., 0., 0.]];
        let mut faces = Vec::new();
        for i in 0..300 {
            p.push([0., 1., i as f32]);
            faces.push([0, 1, i + 2]);
        }
        for i in 0..100u32 {
            let k = p.len() as u32;
            let z = i as f32;
            p.extend([[0., 0., z], [1., 0., z], [1., 1., z]]);
            faces.push([k, k + 1, k + 2]);
        }
        let cut = build_meshlets_from_tris(&p, &faces);
        assert_eq!(cut, build_meshlets_from_tris(&p, &faces));
        let mut after = Vec::new();
        for (tris, _, _, _) in cut {
            assert!(tris.len() <= MAX_MESHLET_TRIS);
            assert!(tris.iter().flatten().collect::<HashSet<_>>().len() <= MAX_MESHLET_VERTS);
            after.extend(tris);
        }
        after.sort_unstable();
        faces.sort_unstable();
        assert_eq!(after, faces);
    }

    #[test]
    fn adjacency_beats_identical_morton_codes_across_disjoint_sheets() {
        let mut p = Vec::new();
        let mut faces = Vec::new();
        for _ in 0..2 {
            let start = p.len() as u32;
            for i in 0..81u32 {
                p.push([(i % 9) as f32, (i / 9) as f32, 0.]);
                if i % 9 != 8 && i < 72 {
                    let k = start + i;
                    faces.extend([[k, k + 1, k + 9], [k + 10, k + 9, k + 1]]);
                }
            }
        }
        let cut = build_meshlets_from_tris(&p, &faces);
        assert_eq!(cut.len(), 2);
        for (tris, _, _, _) in cut {
            assert_eq!(tris.len(), 128);
            let sheet = tris[0][0] / 81;
            assert!(tris.iter().flatten().all(|&v| v / 81 == sheet));
        }
    }

    #[test]
    fn balanced_partition_exchanges_crossing_edges() {
        let mut graph = vec![Vec::new(); 8];
        for (a, b) in [(0, 4), (1, 5), (2, 6), (3, 7)] {
            graph[a].push((b, 16));
            graph[b].push((a, 16));
        }
        let mut groups = Vec::new();
        bisect(
            &mut [0, 1, 2, 3, 4, 5, 6, 7],
            &graph,
            &mut [0; 8],
            4,
            &mut |part| groups.push(part.to_vec()),
        );
        assert_eq!(groups.len(), 2);
        for part in groups {
            assert_eq!(part.len(), 4);
            assert!(part.iter().all(|&i| part.contains(&(i ^ 4))));
        }
    }
}
