//! PCA KD-Tree spatial index with exact Parseval lower-bound pruning in `K <= 8` orthonormal dims.

use super::{LEAF_SIZE, SmallStack};

const MAX_PCA_DIMS: usize = 8;

#[derive(Default)]
struct KdNode {
    low: [f32; MAX_PCA_DIMS],
    high: [f32; MAX_PCA_DIMS],
    /// For leaves (`count > 0`): start index in `order`.
    /// For internal nodes (`count == 0`): index of left child (`right = first + 1`).
    first: usize,
    count: usize,
}

impl KdNode {
    #[inline]
    fn lower_bound_sq(&self, p: &[f32; MAX_PCA_DIMS], k: usize) -> f64 {
        let mut s = 0.0f64;
        for (i, &v) in p.iter().enumerate().take(k) {
            let d = (self.low[i] - v).max(v - self.high[i]).max(0.0) as f64;
            s += d * d;
        }
        s
    }
}

pub(in crate::motion_bank::pose_search) struct PcaKdTreeIndex {
    dims: usize,
    k: usize,
    mean: Vec<f32>,
    /// `k` orthonormal basis rows, each of length `dims` (flattened `k * dims`).
    basis: Vec<f32>,
    nodes: Vec<KdNode>,
    order: Vec<usize>,
}

impl PcaKdTreeIndex {
    pub(super) fn build(samples: &[usize], matrix: &[f32], dims: usize) -> Self {
        let n = samples.len();
        let k = dims.min(MAX_PCA_DIMS);
        let (mean, basis) = compute_pca_basis(samples, matrix, dims, k);

        let mut points: Vec<(usize, [f32; MAX_PCA_DIMS])> = samples
            .iter()
            .map(|&s| {
                let row = &matrix[s * dims..(s + 1) * dims];
                (s, project_row(row, &mean, &basis, dims, k))
            })
            .collect();

        let mut nodes = Vec::new();
        let mut order = Vec::with_capacity(n);
        build_kd_recursive(&mut points, k, &mut nodes, &mut order);

        Self {
            dims,
            k,
            mean,
            basis,
            nodes,
            order,
        }
    }

    pub(super) fn search(
        &self,
        query: &[f32],
        min_adjustment: f64,
        mut best: f64,
        visit: &mut impl FnMut(usize) -> f64,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        let projected = project_row(query, &self.mean, &self.basis, self.dims, self.k);
        // Conservative f32 rounding guard so Parseval pruning never drops exact ties.
        const EPS: f64 = 1e-4;
        let mut stack = SmallStack::new((0usize, self.nodes[0].lower_bound_sq(&projected, self.k)));

        while let Some((node_idx, lb)) = stack.pop() {
            if lb + min_adjustment > best + EPS {
                continue;
            }
            let node = &self.nodes[node_idx];
            if node.count > 0 {
                for &sample in &self.order[node.first..node.first + node.count] {
                    best = visit(sample);
                }
            } else {
                let left = node.first;
                let right = left + 1;
                let dl = self.nodes[left].lower_bound_sq(&projected, self.k);
                let dr = self.nodes[right].lower_bound_sq(&projected, self.k);
                let limit = best + EPS;
                // Push far child first so near child is popped next.
                let (first_child, second_child) = if dl <= dr {
                    ((right, dr), (left, dl))
                } else {
                    ((left, dl), (right, dr))
                };
                for child in [first_child, second_child] {
                    if child.1 + min_adjustment <= limit {
                        stack.push(child);
                    }
                }
            }
        }
    }
}

/// Extract sample mean and top `k` orthonormal principal axes via power iteration,
/// Gram-Schmidt orthogonalization, and Hotelling deflation.
fn compute_pca_basis(
    samples: &[usize],
    matrix: &[f32],
    dims: usize,
    k: usize,
) -> (Vec<f32>, Vec<f32>) {
    let inv_n = 1.0 / (samples.len() as f64);
    let mut mean64 = vec![0.0f64; dims];
    for &s in samples {
        let row = &matrix[s * dims..(s + 1) * dims];
        for (m, &x) in mean64.iter_mut().zip(row) {
            *m += x as f64;
        }
    }
    for m in &mut mean64 {
        *m *= inv_n;
    }
    let mean: Vec<f32> = mean64.iter().map(|&v| v as f32).collect();

    let mut cov = vec![0.0f64; dims * dims];
    let mut centered = vec![0.0f64; dims];
    for &s in samples {
        let row = &matrix[s * dims..(s + 1) * dims];
        for j in 0..dims {
            centered[j] = row[j] as f64 - mean64[j];
        }
        for r in 0..dims {
            let cr = centered[r];
            if cr == 0.0 {
                continue;
            }
            let cov_row = &mut cov[r * dims..(r + 1) * dims];
            for c in r..dims {
                cov_row[c] += cr * centered[c];
            }
        }
    }
    for r in 0..dims {
        for c in r..dims {
            let v = cov[r * dims + c] * inv_n;
            cov[r * dims + c] = v;
            cov[c * dims + r] = v;
        }
    }

    let mut basis64: Vec<Vec<f64>> = Vec::with_capacity(k);
    let mut work = vec![0.0f64; dims];
    for axis_idx in 0..k {
        let mut v = vec![0.0f64; dims];
        for (j, slot) in v.iter_mut().enumerate() {
            *slot = ((j + axis_idx * 7 + 1) as f64).sin() + 0.5;
        }
        orthonormalize_or_canonical(&mut v, &basis64);

        for _ in 0..24 {
            for r in 0..dims {
                let cov_row = &cov[r * dims..(r + 1) * dims];
                let mut sum = 0.0f64;
                for c in 0..dims {
                    sum += cov_row[c] * v[c];
                }
                work[r] = sum;
            }
            orthogonalize(&mut work, &basis64);
            let norm = vec_norm(&work);
            if norm <= 1e-12 {
                break;
            }
            let inv = 1.0 / norm;
            for j in 0..dims {
                v[j] = work[j] * inv;
            }
        }
        // Final Gram-Schmidt pass to guarantee strict orthonormality (Parseval bound).
        orthonormalize_or_canonical(&mut v, &basis64);

        // Deflate covariance: C <- C - lambda * v * v^T.
        let mut lambda = 0.0f64;
        for r in 0..dims {
            let cov_row = &cov[r * dims..(r + 1) * dims];
            let mut dot = 0.0f64;
            for c in 0..dims {
                dot += cov_row[c] * v[c];
            }
            lambda += v[r] * dot;
        }
        if lambda > 0.0 {
            for r in 0..dims {
                let lvr = lambda * v[r];
                let cov_row = &mut cov[r * dims..(r + 1) * dims];
                for c in 0..dims {
                    cov_row[c] -= lvr * v[c];
                }
            }
        }
        basis64.push(v);
    }

    let mut basis = Vec::with_capacity(k * dims);
    for row in &basis64 {
        basis.extend(row.iter().map(|&x| x as f32));
    }
    (mean, basis)
}

fn build_kd_recursive(
    points: &mut [(usize, [f32; MAX_PCA_DIMS])],
    k: usize,
    nodes: &mut Vec<KdNode>,
    order: &mut Vec<usize>,
) -> usize {
    let idx = nodes.len();
    nodes.push(KdNode::default());
    fill_kd_slot(idx, points, k, nodes, order);
    idx
}

fn fill_kd_slot(
    slot: usize,
    points: &mut [(usize, [f32; MAX_PCA_DIMS])],
    k: usize,
    nodes: &mut Vec<KdNode>,
    order: &mut Vec<usize>,
) {
    let mut low = [f32::INFINITY; MAX_PCA_DIMS];
    let mut high = [f32::NEG_INFINITY; MAX_PCA_DIMS];
    for (_, p) in points.iter() {
        for i in 0..k {
            low[i] = low[i].min(p[i]);
            high[i] = high[i].max(p[i]);
        }
    }
    if points.len() <= LEAF_SIZE {
        let first = order.len();
        order.extend(points.iter().map(|&(s, _)| s));
        nodes[slot] = KdNode {
            low,
            high,
            first,
            count: points.len(),
        };
        return;
    }

    let mut best_axis = 0usize;
    let mut best_spread = -1.0f32;
    for i in 0..k {
        let spread = high[i] - low[i];
        if spread > best_spread {
            best_spread = spread;
            best_axis = i;
        }
    }
    let mid = points.len() / 2;
    points.select_nth_unstable_by(mid, |a, b| a.1[best_axis].total_cmp(&b.1[best_axis]));

    let left_slot = nodes.len();
    nodes.push(KdNode::default());
    nodes.push(KdNode::default());
    nodes[slot] = KdNode {
        low,
        high,
        first: left_slot,
        count: 0,
    };

    let (left_pts, right_pts) = points.split_at_mut(mid);
    fill_kd_slot(left_slot, left_pts, k, nodes, order);
    fill_kd_slot(left_slot + 1, right_pts, k, nodes, order);
}

#[inline]
fn project_row(
    row: &[f32],
    mean: &[f32],
    basis: &[f32],
    dims: usize,
    k: usize,
) -> [f32; MAX_PCA_DIMS] {
    let mut out = [0.0f32; MAX_PCA_DIMS];
    for a in 0..k {
        let axis = &basis[a * dims..(a + 1) * dims];
        let mut dot = 0.0f64;
        for j in 0..dims {
            dot += (row[j] as f64 - mean[j] as f64) * axis[j] as f64;
        }
        out[a] = dot as f32;
    }
    out
}

fn orthonormalize_or_canonical(v: &mut [f64], prior: &[Vec<f64>]) {
    orthogonalize(v, prior);
    if normalize_vec(v) {
        return;
    }
    // Fallback to canonical standard basis vector orthogonal to prior axes.
    for e in 0..v.len() {
        v.fill(0.0);
        v[e] = 1.0;
        orthogonalize(v, prior);
        if normalize_vec(v) {
            break;
        }
    }
}

fn orthogonalize(v: &mut [f64], prior: &[Vec<f64>]) {
    for u in prior {
        let dot: f64 = v.iter().zip(u).map(|(&a, &b)| a * b).sum();
        for (vi, &ui) in v.iter_mut().zip(u) {
            *vi -= dot * ui;
        }
    }
}

fn vec_norm(v: &[f64]) -> f64 {
    v.iter().map(|&x| x * x).sum::<f64>().sqrt()
}

fn normalize_vec(v: &mut [f64]) -> bool {
    let n = vec_norm(v);
    if n <= 1e-12 || !n.is_finite() {
        return false;
    }
    let inv = 1.0 / n;
    for x in v.iter_mut() {
        *x *= inv;
    }
    true
}
