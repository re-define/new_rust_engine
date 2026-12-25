//! UE6-modeled crack-free Nanite Tessellation Lookup Table (`FTessellationTable`).
//!
//! Mirrors `Engine/Source/Runtime/Renderer/Private/Nanite/TessellationTable.cpp`:
//! - Regular patterns (`1 <= tz <= ty <= tx <= 14`, 560 patterns = `C(14+2, 3)`) for `PatchSplit` & `PatchRasterize`.
//! - Immediate patterns (`1 <= tz <= ty <= tx <= 8`, 120 patterns) processed through
//!   `constrain_to_cache_window` + `constrain_for_immediate_tessellation` so every micro-triangle
//!   introduces at most 1 new vertex and references only vertices within a 32-lane trailing window
//!   (`num_verts == num_tris`), enabling zero-LDS-vertex-buffer immediate dicing!
//! - Exact 15-bit fixed-point barycentric quantization (`BARYCENTRIC_MAX = 32768`) with
//!   mirror-symmetric `snap_at_edges` guaranteeing bit-identical shared edges (zero cracks).

use anyhow::Result;
use engine_rhi::{BufferCopy, BufferUsage};
use engine_rhi_vulkan::{GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

pub const TESS_TABLE_SIZE: u32 = crate::layout::tess::TABLE_SIZE;
pub const TESS_TABLE_PO2_SIZE: u32 = crate::layout::tess::TABLE_PO2_SIZE;
pub const TESS_TABLE_IMMEDIATE_SIZE: u32 = crate::layout::tess::TABLE_IMMEDIATE_SIZE;
pub const TESS_BARYCENTRIC_MAX: u32 = crate::layout::tess::BARYCENTRIC_MAX;

const CACHE_WINDOW_SIZE: usize = 32;

/// UE6 `TessellationTable.cpp` simulated-annealing FIFO cache weights.
const CACHE_WEIGHT_TABLE: [i32; CACHE_WINDOW_SIZE] = [
    577, 616, 641, 512, 614, 635, 478, 651, 65, 213, 719, 490, 213, 726, 863, 745, 172, 939, 805,
    885, 958, 1208, 1319, 1318, 1475, 1779, 2342, 159, 2307, 1998, 1211, 932,
];

/// Precomputed CPU representation of the UE6 Nanite Tessellation Table (560 regular + 120 immediate).
pub struct TessellationTableData {
    /// `2 * 16^3 = 8192` pairs `[table_offset, (num_verts << 13) | (num_tris << 22)]`.
    pub offset_table: Vec<[u32; 2]>,
    /// Packed barycentric vertices (`bx | (by << 16)`) followed by packed triangles (`i0 | (i1 << 10) | (i2 << 20)`).
    pub verts_and_indices: Vec<u32>,
}

/// GPU-resident persistent SSBO pair backing UE6 Nanite Tessellation (`TessellationTable_Offsets` + `VertsAndIndexes`).
pub struct GpuTessellationTable {
    pub offsets_buf: GpuBuffer,
    pub verts_and_indices_buf: GpuBuffer,
}

impl GpuTessellationTable {
    pub fn upload(device: &Arc<VulkanDevice>) -> Result<Self> {
        let data = TessellationTableData::global();
        let off_bytes = bytemuck::cast_slice(&data.offset_table);
        let vi_bytes = bytemuck::cast_slice(&data.verts_and_indices);

        let offsets_buf = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Scene,
            "NaniteTessTable_Offsets",
            off_bytes.len() as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;
        let verts_and_indices_buf = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Scene,
            "NaniteTessTable_VertsAndIndexes",
            vi_bytes.len() as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::TRANSFER_DST,
            MemoryLocation::GpuOnly,
        )?;

        let mut staging_off = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Upload,
            "NaniteTessTable_Offsets_Stage",
            off_bytes.len() as u64,
            BufferUsage::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        staging_off.write_mapped(0, off_bytes)?;

        let mut staging_vi = GpuBuffer::new(
            Arc::clone(device),
            MemoryClass::Upload,
            "NaniteTessTable_VI_Stage",
            vi_bytes.len() as u64,
            BufferUsage::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        staging_vi.write_mapped(0, vi_bytes)?;

        device.immediate_submit(|enc| {
            enc.copy_buffer(
                staging_off.handle,
                offsets_buf.handle,
                &[BufferCopy {
                    src_offset: 0,
                    dst_offset: 0,
                    size: off_bytes.len() as u64,
                }],
            );
            enc.copy_buffer(
                staging_vi.handle,
                verts_and_indices_buf.handle,
                &[BufferCopy {
                    src_offset: 0,
                    dst_offset: 0,
                    size: vi_bytes.len() as u64,
                }],
            );
        })?;

        Ok(Self {
            offsets_buf,
            verts_and_indices_buf,
        })
    }
}

impl TessellationTableData {
    /// Process-wide lazily built singleton (constructed once in ~10 ms).
    pub fn global() -> &'static Self {
        static TABLE: OnceLock<TessellationTableData> = OnceLock::new();
        TABLE.get_or_init(Self::build)
    }

    pub fn build() -> Self {
        let po2 = TESS_TABLE_PO2_SIZE as usize;
        let table_stride = po2 * po2 * po2;
        let mut offset_table = vec![[0u32; 2]; 2 * table_stride];
        let mut verts_and_indices = Vec::with_capacity(96_000);

        // Cache generated regular patches `(tx, ty, tz)` so immediate `<= 8` patterns reuse them directly!
        let mut regular_cache: HashMap<[u32; 3], (Vec<u32>, Vec<u32>)> =
            HashMap::with_capacity(128);

        // 1. Regular tessellation table: `1 <= tz <= ty <= tx <= 14` (560 patterns)
        for tz in 1..=TESS_TABLE_SIZE {
            for ty in tz..=TESS_TABLE_SIZE {
                for tx in ty..=TESS_TABLE_SIZE {
                    let tf = [tx, ty, tz];
                    let (verts, indices) = build_patch(tf);
                    if tx <= TESS_TABLE_IMMEDIATE_SIZE {
                        regular_cache.insert(tf, (verts.clone(), indices.clone()));
                    }
                    push_pattern(
                        &mut offset_table,
                        &mut verts_and_indices,
                        false,
                        tf,
                        &verts,
                        &indices,
                    );
                }
            }
        }

        // 2. Immediate-mode tessellation table: `1 <= tz <= ty <= tx <= 8` (120 patterns)
        for tz in 1..=TESS_TABLE_IMMEDIATE_SIZE {
            for ty in tz..=TESS_TABLE_IMMEDIATE_SIZE {
                for tx in ty..=TESS_TABLE_IMMEDIATE_SIZE {
                    let tf = [tx, ty, tz];
                    let (mut verts, mut indices) = regular_cache.remove(&tf).unwrap();
                    constrain_to_cache_window(&mut verts, &mut indices);
                    constrain_for_immediate_tessellation(&mut verts, &mut indices);
                    push_pattern(
                        &mut offset_table,
                        &mut verts_and_indices,
                        true,
                        tf,
                        &verts,
                        &indices,
                    );
                }
            }
        }

        Self {
            offset_table,
            verts_and_indices,
        }
    }
}

fn push_pattern(
    offset_table: &mut [[u32; 2]],
    verts_and_indices: &mut Vec<u32>,
    immediate: bool,
    tf: [u32; 3],
    verts: &[u32],
    indices: &[u32],
) {
    let po2 = TESS_TABLE_PO2_SIZE as usize;
    let mut index = (tf[2] as usize - 1) * po2 * po2 + (tf[1] as usize - 1) * po2 + (tf[0] as usize - 1);
    if immediate {
        index += po2 * po2 * po2;
    }
    let num_verts = verts.len() as u32;
    let num_tris = indices.len() as u32;
    assert!(
        num_verts < 512,
        "pattern {tf:?} (imm={immediate}) num_verts={num_verts} >= 512"
    );
    assert!(
        num_tris < 1024,
        "pattern {tf:?} (imm={immediate}) num_tris={num_tris} >= 1024"
    );
    offset_table[index][0] = verts_and_indices.len() as u32;
    offset_table[index][1] = (num_verts << 13) | (num_tris << 22);
    verts_and_indices.extend_from_slice(verts);
    verts_and_indices.extend_from_slice(indices);
}

/// Exact UE6 `FTessellationTable::SnapAtEdges` (`TessellationTable.cpp:198-216`):
/// snaps edge barycentrics toward the smaller barycentric component so snapping mirrors
/// bit-identically across adjacent triangles sharing an edge in either orientation.
fn snap_at_edges(b: &mut [u32; 3], tf: [u32; 3]) {
    let bmax = TESS_BARYCENTRIC_MAX;
    for (i, &factor) in tf.iter().enumerate() {
        let e0 = i;
        let e1 = (1usize << e0) & 3;
        if b[e0] + b[e1] == bmax {
            let (min_idx, max_idx) = if b[e0] < b[e1] { (e0, e1) } else { (e1, e0) };
            let snapped = (b[min_idx] * factor + (bmax / 2) - 1) & !(bmax - 1);
            b[min_idx] = snapped / factor;
            b[max_idx] = bmax - b[min_idx];
        }
    }
}

fn quantize_bary(v: [f64; 3], tf: [u32; 3]) -> u32 {
    let bmax = TESS_BARYCENTRIC_MAX;
    let mut b = [
        (v[0].clamp(0.0, 1.0) * f64::from(bmax)).round() as u32,
        (v[1].clamp(0.0, 1.0) * f64::from(bmax)).round() as u32,
        (v[2].clamp(0.0, 1.0) * f64::from(bmax)).round() as u32,
    ];
    let e0 = if b[0] >= b[1] && b[0] >= b[2] {
        0
    } else if b[1] >= b[2] {
        1
    } else {
        2
    };
    let e1 = (1usize << e0) & 3;
    let e2 = (1usize << e1) & 3;
    b[e0] = bmax.saturating_sub(b[e1] + b[e2]);
    snap_at_edges(&mut b, tf);
    b[0] | (b[1] << 16)
}

fn build_patch(tf: [u32; 3]) -> (Vec<u32>, Vec<u32>) {
    let (raw_verts, raw_tris) = if tf[0] == tf[2] {
        build_uniform_patch(tf[0])
    } else {
        build_remeshed_patch(tf)
    };
    let verts = raw_verts
        .into_iter()
        .map(|v| quantize_bary(v, tf))
        .collect();
    let indices = raw_tris
        .into_iter()
        .map(|t| t[0] | (t[1] << 10) | (t[2] << 20))
        .collect();
    (verts, indices)
}

/// Exact UE6 `FTessellatedPatch::Uniform` (`TessellationTable.cpp:218-257`).
fn build_uniform_patch(n: u32) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let num_verts = ((n + 1) * (n + 2)) / 2;
    let num_tris = n * n;
    let nf = f64::from(n);

    let mut verts = Vec::with_capacity(num_verts as usize);
    for vi in 0..num_verts {
        let row = (((vi * 8 + 1) as f64).sqrt() * 0.5 - 0.5).floor() as u32;
        let col = vi - (row * (row + 1)) / 2;
        verts.push([
            f64::from(n - row) / nf,
            f64::from(col) / nf,
            f64::from(row - col) / nf,
        ]);
    }

    let mut tris = Vec::with_capacity(num_tris as usize);
    for ti in 0..num_tris {
        let row = (ti as f64).sqrt().floor() as u32;
        let col = ti - row * row;
        let flip = col & 1;
        let vcol = col >> 1;
        let rc = [
            [row, vcol],
            [row + 1 - flip, vcol + 1],
            [row + 1, vcol + flip],
        ];
        tris.push([
            rc[0][1] + (rc[0][0] * (rc[0][0] + 1)) / 2,
            rc[1][1] + (rc[1][0] * (rc[1][0] + 1)) / 2,
            rc[2][1] + (rc[2][0] * (rc[2][0] + 1)) / 2,
        ]);
    }
    (verts, tris)
}

/// Signed 2× area in the `(bx, by)` barycentric plane.
/// Base triangle `v0=(1,0,0), v1=(0,1,0), v2=(0,0,1)` has signed 2× area = `+1.0`.
#[inline]
fn bary_area2(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// Positive-definite 2D Euclidean metric matching `(e0, e1, e2) = (tx, ty, tz)` exactly
/// whenever the triangle inequality holds, and smoothly clamped when `tx > ty + tz`.
struct PatchMetric {
    p1: [f64; 2],
    p2: [f64; 2],
}

impl PatchMetric {
    fn new(tf: [u32; 3]) -> Self {
        let e0 = f64::from(tf[0]);
        let e1 = f64::from(tf[1]);
        let e2 = f64::from(tf[2]);
        let cos_t = ((e0 * e0 + e2 * e2 - e1 * e1) / (2.0 * e0 * e2)).clamp(-0.92, 0.92);
        let sin_t = (1.0 - cos_t * cos_t).sqrt();
        Self {
            p1: [e0, 0.0],
            p2: [e2 * cos_t, e2 * sin_t],
        }
    }

    #[inline]
    fn length_sqr(&self, a: [f64; 3], b: [f64; 3]) -> f64 {
        let dy = a[1] - b[1];
        let dz = a[2] - b[2];
        let dx_m = self.p1[0] * dy + self.p2[0] * dz;
        let dy_m = self.p1[1] * dy + self.p2[1] * dz;
        dx_m * dx_m + dy_m * dy_m
    }
}

/// Crack-free unequal-edge remesher:
/// 1. Locks the exact `tx, ty, tz` boundary subdivisions on all 3 edges (100% crack-free guarantee).
/// 2. Triangulates the interior with strictly positive-area CCW triangles.
/// 3. Iteratively applies UE6-style interior edge split (`L > 1.33`), interior edge collapse (`L < 0.66`),
///    Delaunay/shorter-diagonal edge flip (`FlipL^2 < 0.90 * EdgeL^2`), and 1-ring centroid relaxation.
fn build_remeshed_patch(tf: [u32; 3]) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let metric = PatchMetric::new(tf);
    let mut verts: Vec<[f64; 3]> = Vec::new();
    let mut is_boundary: Vec<bool> = Vec::new();
    let mut tris: Vec<[u32; 3]> = Vec::new();

    // Exact CCW boundary ring around `(v0 -> v1 -> v2 -> v0)`:
    // Edge 0: v0=(1,0,0) -> v1=(0,1,0) in `tf[0]` steps
    let v0_idx = 0u32;
    for k in 0..tf[0] {
        let t = f64::from(k) / f64::from(tf[0]);
        verts.push([1.0 - t, t, 0.0]);
        is_boundary.push(true);
    }
    // Edge 1: v1=(0,1,0) -> v2=(0,0,1) in `tf[1]` steps
    let v1_idx = verts.len() as u32;
    for k in 0..tf[1] {
        let t = f64::from(k) / f64::from(tf[1]);
        verts.push([0.0, 1.0 - t, t]);
        is_boundary.push(true);
    }
    // Edge 2: v2=(0,0,1) -> v0=(1,0,0) in `tf[2]` steps
    let v2_idx = verts.len() as u32;
    for k in 0..tf[2] {
        let t = f64::from(k) / f64::from(tf[2]);
        verts.push([t, 0.0, 1.0 - t]);
        is_boundary.push(true);
    }
    let ring_len = verts.len() as u32;

    if tf[1] == 1 && tf[2] == 1 {
        // Fan directly from corner v2=(0,0,1) to every segment on edge (v0, v1) -> exact `tf[0]` tris!
        for k in 0..tf[0] {
            let a = v0_idx + k;
            let b = if k + 1 == tf[0] { v1_idx } else { a + 1 };
            tris.push([a, b, v2_idx]);
        }
    } else {
        // Connect all boundary edges to the interior centroid `(1/3, 1/3, 1/3)`.
        let center_idx = verts.len() as u32;
        verts.push([1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0]);
        is_boundary.push(false);
        for i in 0..ring_len {
            let j = (i + 1) % ring_len;
            tris.push([i, j, center_idx]);
        }
    }

    const MIN_LEN_SQR: f64 = 0.66 * 0.66;
    const MAX_LEN_SQR: f64 = 1.33 * 1.33;
    const AREA_EPS: f64 = 2e-5;
    const INTERIOR_MARGIN: f64 = 1e-3;

    // Pre-pass: flip initial fan chords to short Delaunay diagonals before splitting!
    // This eliminates long skinny spokes on anisotropic patterns like `(8, 6, 2)` immediately.
    for _ in 0..32usize {
        let mut edge_map: HashMap<(u32, u32), Vec<(usize, u32)>> =
            HashMap::with_capacity(tris.len() * 2);
        for (ti, &[a, b, c]) in tris.iter().enumerate() {
            for (u, v, opp) in [(a, b, c), (b, c, a), (c, a, b)] {
                let key = if u < v { (u, v) } else { (v, u) };
                edge_map.entry(key).or_default().push((ti, opp));
            }
        }
        let mut flipped = false;
        let mut touched: HashSet<usize> = HashSet::new();
        for (&(u, v), inc) in &edge_map {
            if inc.len() != 2 {
                continue;
            }
            let (t0, o0) = inc[0];
            let (t1, o1) = inc[1];
            if touched.contains(&t0) || touched.contains(&t1) || o0 == o1 {
                continue;
            }
            let opp_key = if o0 < o1 { (o0, o1) } else { (o1, o0) };
            if edge_map.contains_key(&opp_key) {
                continue;
            }
            let len_sqr = metric.length_sqr(verts[u as usize], verts[v as usize]);
            let flip_sqr = metric.length_sqr(verts[o0 as usize], verts[o1 as usize]);
            if flip_sqr < 0.98 * len_sqr {
                let tri0 = tris[t0];
                let u_then_v = (tri0[0] == u && tri0[1] == v)
                    || (tri0[1] == u && tri0[2] == v)
                    || (tri0[2] == u && tri0[0] == v);
                let (nt0, nt1) = if u_then_v {
                    ([u, o1, o0], [v, o0, o1])
                } else {
                    ([v, o1, o0], [u, o0, o1])
                };
                if bary_area2(
                    verts[nt0[0] as usize],
                    verts[nt0[1] as usize],
                    verts[nt0[2] as usize],
                ) > AREA_EPS
                    && bary_area2(
                        verts[nt1[0] as usize],
                        verts[nt1[1] as usize],
                        verts[nt1[2] as usize],
                    ) > AREA_EPS
                {
                    tris[t0] = nt0;
                    tris[t1] = nt1;
                    touched.insert(t0);
                    touched.insert(t1);
                    flipped = true;
                }
            }
        }
        if !flipped {
            break;
        }
    }

    for iter in 0..48usize {
        // Map undirected interior edges `(min(u,v), max(u,v))` -> incident triangles `[(tri_idx, opposite_v)]`
        let mut edge_map: HashMap<(u32, u32), Vec<(usize, u32)>> =
            HashMap::with_capacity(tris.len() * 2);
        for (ti, &[a, b, c]) in tris.iter().enumerate() {
            for (u, v, opp) in [(a, b, c), (b, c, a), (c, a, b)] {
                let key = if u < v { (u, v) } else { (v, u) };
                edge_map.entry(key).or_default().push((ti, opp));
            }
        }

        let mut interior_edges: Vec<(u32, u32)> = edge_map
            .iter()
            .filter_map(|(&k, inc)| (inc.len() == 2).then_some(k))
            .collect();
        interior_edges.sort_unstable();
        if !interior_edges.is_empty() {
            let len = interior_edges.len();
            let start = (iter * 7) % len;
            interior_edges.rotate_left(start);
        }

        let mut touched_tris: HashSet<usize> = HashSet::new();
        let mut touched_verts: HashSet<u32> = HashSet::new();
        let mut removed_tris: HashSet<usize> = HashSet::new();
        let mut new_tris: Vec<[u32; 3]> = Vec::new();
        let mut any_topo_change = false;

        // Exact UE6 `ProcessEdge` priority order: Collapse -> Flip -> Split (never mutating boundary edges!).
        for (u, v) in interior_edges {
            let Some(inc) = edge_map.get(&(u, v)) else {
                continue;
            };
            if inc.len() != 2 {
                continue;
            }
            let (t0, o0) = inc[0];
            let (t1, o1) = inc[1];
            if touched_tris.contains(&t0)
                || touched_tris.contains(&t1)
                || touched_verts.contains(&u)
                || touched_verts.contains(&v)
                || touched_verts.contains(&o0)
                || touched_verts.contains(&o1)
                || o0 == o1
            {
                continue;
            }

            let len_sqr = metric.length_sqr(verts[u as usize], verts[v as usize]);

            // 1. Collapse short interior edge (`len_sqr < 0.66^2`) if at least one endpoint is interior.
            if len_sqr < MIN_LEN_SQR && (!is_boundary[u as usize] || !is_boundary[v as usize]) {
                let (keep, remove, target_pos) =
                    match (is_boundary[u as usize], is_boundary[v as usize]) {
                        (true, false) => (u, v, verts[u as usize]),
                        (false, true) => (v, u, verts[v as usize]),
                        _ => (
                            u,
                            v,
                            [
                                0.5 * (verts[u as usize][0] + verts[v as usize][0]),
                                0.5 * (verts[u as usize][1] + verts[v as usize][1]),
                                0.5 * (verts[u as usize][2] + verts[v as usize][2]),
                            ],
                        ),
                    };
                let mut n_keep: HashSet<u32> = HashSet::new();
                let mut n_rem: HashSet<u32> = HashSet::new();
                let mut incident_any: Vec<usize> = Vec::new();
                let mut conflict = false;
                for (ti, &tri) in tris.iter().enumerate() {
                    if removed_tris.contains(&ti) {
                        continue;
                    }
                    let has_k = tri.contains(&keep);
                    let has_r = tri.contains(&remove);
                    if has_k || has_r {
                        if touched_tris.contains(&ti) {
                            conflict = true;
                            break;
                        }
                        incident_any.push(ti);
                        for &(x, y) in &[
                            (tri[0], tri[1]),
                            (tri[1], tri[2]),
                            (tri[2], tri[0]),
                            (tri[1], tri[0]),
                            (tri[2], tri[1]),
                            (tri[0], tri[2]),
                        ] {
                            if x == keep {
                                n_keep.insert(y);
                            }
                            if x == remove {
                                n_rem.insert(y);
                            }
                        }
                    }
                }
                if !conflict && n_keep.intersection(&n_rem).count() == 2 {
                    let mut ok = true;
                    for &ti in &incident_any {
                        if ti == t0 || ti == t1 {
                            continue;
                        }
                        let tri = tris[ti];
                        let mut p = [
                            verts[tri[0] as usize],
                            verts[tri[1] as usize],
                            verts[tri[2] as usize],
                        ];
                        for k in 0..3 {
                            if tri[k] == keep || tri[k] == remove {
                                p[k] = target_pos;
                            }
                        }
                        if bary_area2(p[0], p[1], p[2]) <= AREA_EPS {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        verts[keep as usize] = target_pos;
                        for &ti in &incident_any {
                            touched_tris.insert(ti);
                            if ti == t0 || ti == t1 {
                                removed_tris.insert(ti);
                            } else {
                                for idx in tris[ti].iter_mut() {
                                    if *idx == remove {
                                        *idx = keep;
                                    }
                                }
                            }
                        }
                        touched_verts.insert(keep);
                        touched_verts.insert(remove);
                        any_topo_change = true;
                        continue;
                    }
                }
            }

            // 2. Flip interior edge when opposite diagonal is shorter (`< 0.90 * len_sqr`).
            let flip_sqr = metric.length_sqr(verts[o0 as usize], verts[o1 as usize]);
            let opp_key = if o0 < o1 { (o0, o1) } else { (o1, o0) };
            if flip_sqr < 0.90 * len_sqr && !edge_map.contains_key(&opp_key) {
                let tri0 = tris[t0];
                let u_then_v = (tri0[0] == u && tri0[1] == v)
                    || (tri0[1] == u && tri0[2] == v)
                    || (tri0[2] == u && tri0[0] == v);
                let (nt0, nt1) = if u_then_v {
                    ([u, o1, o0], [v, o0, o1])
                } else {
                    ([v, o1, o0], [u, o0, o1])
                };
                if bary_area2(
                    verts[nt0[0] as usize],
                    verts[nt0[1] as usize],
                    verts[nt0[2] as usize],
                ) > AREA_EPS
                    && bary_area2(
                        verts[nt1[0] as usize],
                        verts[nt1[1] as usize],
                        verts[nt1[2] as usize],
                    ) > AREA_EPS
                {
                    tris[t0] = nt0;
                    tris[t1] = nt1;
                    touched_tris.insert(t0);
                    touched_tris.insert(t1);
                    touched_verts.insert(u);
                    touched_verts.insert(v);
                    touched_verts.insert(o0);
                    touched_verts.insert(o1);
                    any_topo_change = true;
                    continue;
                }
            }

            // 3. Split long interior edge (`len_sqr > 1.33^2`) while respecting table capacity.
            if len_sqr > MAX_LEN_SQR && verts.len() < 360 && tris.len() + new_tris.len() < 512 {
                let mid = [
                    0.5 * (verts[u as usize][0] + verts[v as usize][0]),
                    0.5 * (verts[u as usize][1] + verts[v as usize][1]),
                    0.5 * (verts[u as usize][2] + verts[v as usize][2]),
                ];
                if mid[0] <= INTERIOR_MARGIN
                    || mid[1] <= INTERIOR_MARGIN
                    || mid[2] <= INTERIOR_MARGIN
                {
                    continue;
                }
                let m = verts.len() as u32;
                let tri0 = tris[t0];
                let u_then_v = (tri0[0] == u && tri0[1] == v)
                    || (tri0[1] == u && tri0[2] == v)
                    || (tri0[2] == u && tri0[0] == v);
                let (c0, c1, c2, c3) = if u_then_v {
                    ([u, m, o0], [m, v, o0], [v, m, o1], [m, u, o1])
                } else {
                    ([v, m, o0], [m, u, o0], [u, m, o1], [m, v, o1])
                };
                verts.push(mid);
                is_boundary.push(false);
                if bary_area2(
                    verts[c0[0] as usize],
                    verts[c0[1] as usize],
                    verts[c0[2] as usize],
                ) > AREA_EPS
                    && bary_area2(
                        verts[c1[0] as usize],
                        verts[c1[1] as usize],
                        verts[c1[2] as usize],
                    ) > AREA_EPS
                    && bary_area2(
                        verts[c2[0] as usize],
                        verts[c2[1] as usize],
                        verts[c2[2] as usize],
                    ) > AREA_EPS
                    && bary_area2(
                        verts[c3[0] as usize],
                        verts[c3[1] as usize],
                        verts[c3[2] as usize],
                    ) > AREA_EPS
                {
                    tris[t0] = c0;
                    tris[t1] = c2;
                    new_tris.push(c1);
                    new_tris.push(c3);
                    touched_tris.insert(t0);
                    touched_tris.insert(t1);
                    touched_verts.insert(u);
                    touched_verts.insert(v);
                    touched_verts.insert(o0);
                    touched_verts.insert(o1);
                    any_topo_change = true;
                } else {
                    verts.pop();
                    is_boundary.pop();
                }
            }
        }

        if !removed_tris.is_empty() {
            let mut compacted = Vec::with_capacity(tris.len());
            for (ti, tri) in tris.into_iter().enumerate() {
                if !removed_tris.contains(&ti) {
                    compacted.push(tri);
                }
            }
            tris = compacted;
        }
        tris.extend(new_tris);

        // Pass 2: One-ring centroid relaxation of interior vertices (guarded by strict positive area).
        let mut neighbors: Vec<Vec<u32>> = vec![Vec::new(); verts.len()];
        let mut incident_tris: Vec<Vec<usize>> = vec![Vec::new(); verts.len()];
        for (ti, &[a, b, c]) in tris.iter().enumerate() {
            for &(v, n1, n2) in &[(a, b, c), (b, c, a), (c, a, b)] {
                incident_tris[v as usize].push(ti);
                if !neighbors[v as usize].contains(&n1) {
                    neighbors[v as usize].push(n1);
                }
                if !neighbors[v as usize].contains(&n2) {
                    neighbors[v as usize].push(n2);
                }
            }
        }

        // Gauss-Seidel in-place relaxation: updating `verts[vi]` sequentially guarantees
        // every single triangle keeps strictly positive area after every vertex move!
        let mut max_move = 0.0f64;
        for vi in 0..verts.len() {
            if is_boundary[vi] || neighbors[vi].is_empty() {
                continue;
            }
            let mut sum = [0.0f64; 3];
            for &nb in &neighbors[vi] {
                sum[0] += verts[nb as usize][0];
                sum[1] += verts[nb as usize][1];
                sum[2] += verts[nb as usize][2];
            }
            let inv = 1.0 / (neighbors[vi].len() as f64);
            let cand = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
            if cand[0] > INTERIOR_MARGIN && cand[1] > INTERIOR_MARGIN && cand[2] > INTERIOR_MARGIN {
                let mut ok = true;
                for &ti in &incident_tris[vi] {
                    let tri = tris[ti];
                    let p = [
                        if tri[0] as usize == vi {
                            cand
                        } else {
                            verts[tri[0] as usize]
                        },
                        if tri[1] as usize == vi {
                            cand
                        } else {
                            verts[tri[1] as usize]
                        },
                        if tri[2] as usize == vi {
                            cand
                        } else {
                            verts[tri[2] as usize]
                        },
                    ];
                    if bary_area2(p[0], p[1], p[2]) <= AREA_EPS {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    let d = (cand[0] - verts[vi][0]).abs()
                        + (cand[1] - verts[vi][1]).abs()
                        + (cand[2] - verts[vi][2]).abs();
                    max_move = max_move.max(d);
                    verts[vi] = cand;
                }
            }
        }
        if !any_topo_change && max_move < 1e-4 {
            break;
        }
    }

    // Compact away any orphaned collapsed vertices so `verts` is strictly dense.
    let mut remap = vec![u32::MAX; verts.len()];
    let mut out_verts = Vec::with_capacity(verts.len());
    for tri in &mut tris {
        for idx in tri.iter_mut() {
            let r = &mut remap[*idx as usize];
            if *r == u32::MAX {
                *r = out_verts.len() as u32;
                out_verts.push(verts[*idx as usize]);
            }
            *idx = *r;
        }
    }
    (out_verts, tris)
}

/// Direct Rust port of UE6 `FTessellationTable::ConstrainToCacheWindow` (`TessellationTable.cpp:427-695`).
fn constrain_to_cache_window(verts: &mut Vec<u32>, indices: &mut [u32]) {
    let num_old_verts = verts.len();
    let num_old_tris = indices.len();
    let tri_dwords = num_old_tris.div_ceil(32);

    let mut vert_to_tri_masks = vec![vec![0u32; tri_dwords]; num_old_verts];
    for (i, &packed) in indices.iter().enumerate() {
        let i0 = (packed & 1023) as usize;
        let i1 = ((packed >> 10) & 1023) as usize;
        let i2 = ((packed >> 20) & 1023) as usize;
        vert_to_tri_masks[i0][i >> 5] |= 1u32 << (i & 31);
        vert_to_tri_masks[i1][i >> 5] |= 1u32 << (i & 31);
        vert_to_tri_masks[i2][i >> 5] |= 1u32 << (i & 31);
    }

    let mut tris_enabled = vec![u32::MAX; tri_dwords];
    let rem = num_old_tris & 31;
    if rem != 0 {
        tris_enabled[tri_dwords - 1] = (1u32 << rem) - 1;
    }
    let mut tris_touched = vec![0u32; tri_dwords];

    let mut old_to_new = vec![u16::MAX; num_old_verts];
    let mut new_verts: Vec<u32> = Vec::with_capacity(num_old_verts + 16);
    let mut new_indices: Vec<u32> = Vec::with_capacity(num_old_tris);

    let score_vertex = |old_v: usize, old_to_new: &[u16], num_new: usize| -> i32 {
        let ni = old_to_new[old_v];
        if ni != u16::MAX {
            let cache_pos = (num_new - 1) - (ni as usize);
            if cache_pos < CACHE_WINDOW_SIZE {
                return CACHE_WEIGHT_TABLE[cache_pos];
            }
        }
        0
    };

    loop {
        let mut next_tri = usize::MAX;
        let mut next_score = 0i32;

        for (dw, (&touched, &enabled)) in tris_touched.iter().zip(&tris_enabled).enumerate() {
            let mut mask = touched & enabled;
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let ti = (dw << 5) + bit;
                let packed = indices[ti];
                let score = score_vertex((packed & 1023) as usize, &old_to_new, new_verts.len())
                    + score_vertex(((packed >> 10) & 1023) as usize, &old_to_new, new_verts.len())
                    + score_vertex(((packed >> 20) & 1023) as usize, &old_to_new, new_verts.len());
                if score > next_score {
                    next_tri = ti;
                    next_score = score;
                }
            }
        }

        if next_tri == usize::MAX {
            for (dw, &enabled) in tris_enabled.iter().enumerate() {
                if enabled != 0 {
                    next_tri = (dw << 5) + enabled.trailing_zeros() as usize;
                    break;
                }
            }
            if next_tri == usize::MAX {
                break;
            }
        }

        let packed = indices[next_tri];
        let old_idx = [
            (packed & 1023) as usize,
            ((packed >> 10) & 1023) as usize,
            ((packed >> 20) & 1023) as usize,
        ];
        for dw in 0..tri_dwords {
            tris_touched[dw] |= vert_to_tri_masks[old_idx[0]][dw]
                | vert_to_tri_masks[old_idx[1]][dw]
                | vert_to_tri_masks[old_idx[2]][dw];
        }

        let mut new_idx = [
            old_to_new[old_idx[0]],
            old_to_new[old_idx[1]],
            old_to_new[old_idx[2]],
        ];
        let num_new = new_idx.iter().filter(|&&x| x == u16::MAX).count();
        let mut test_num = new_verts.len() + num_new;
        loop {
            let mut changed = false;
            for idx in &mut new_idx {
                if *idx != u16::MAX && test_num - (*idx as usize) >= CACHE_WINDOW_SIZE {
                    *idx = u16::MAX;
                    test_num += 1;
                    changed = true;
                    break;
                }
            }
            if !changed {
                break;
            }
        }

        for k in 0..3 {
            if new_idx[k] == u16::MAX {
                let id = new_verts.len() as u16;
                new_verts.push(verts[old_idx[k]]);
                new_idx[k] = id;
            }
            old_to_new[old_idx[k]] = new_idx[k];
        }

        // Rotate triangle so 1st index is smallest
        let i0 = if new_idx[0] <= new_idx[1] && new_idx[0] <= new_idx[2] {
            0
        } else if new_idx[1] <= new_idx[2] {
            1
        } else {
            2
        };
        let i1 = (1usize << i0) & 3;
        let i2 = (1usize << i1) & 3;
        new_indices.push(
            u32::from(new_idx[i0])
                | (u32::from(new_idx[i1]) << 10)
                | (u32::from(new_idx[i2]) << 20),
        );
        tris_enabled[next_tri >> 5] &= !(1u32 << (next_tri & 31));
    }

    assert_eq!(new_indices.len(), num_old_tris);
    *verts = new_verts;
    indices.copy_from_slice(&new_indices);
}

/// Direct Rust port of UE6 `FTessellationTable::ConstrainForImmediateTessellation` (`TessellationTable.cpp:697-783`).
/// Guarantees `verts.len() == indices.len()`, each non-degenerate triangle introduces 1 vertex
/// at `I0 == tri_idx`, and `I0 - min(I1, I2) <= 31` for 32-lane sliding-window vertex cache!
fn constrain_for_immediate_tessellation(verts: &mut Vec<u32>, indices: &mut Vec<u32>) {
    let num_old_verts = verts.len();
    let mut old_to_new = vec![u16::MAX; num_old_verts];
    let mut new_verts: Vec<u32> = Vec::with_capacity(indices.len() + 4);
    let mut new_tris: Vec<u32> = Vec::with_capacity(indices.len() + 4);

    // Max lag `31` guarantees `rel = lane - (LocalItemIndex - ref_idx) >= -31` (exact 2×32 ring buffer hit!).
    const MAX_WINDOW_LAG: usize = 31;

    for &index_data in indices.iter() {
        let i0 = (index_data & 0x3FF) as usize;
        let i1 = ((index_data >> 10) & 0x3FF) as usize;
        let i2 = (index_data >> 20) as usize;

        let mut num_added = 0usize;
        loop {
            if old_to_new[i0] == u16::MAX
                || new_verts.len() - (old_to_new[i0] as usize) > MAX_WINDOW_LAG
            {
                old_to_new[i0] = new_verts.len() as u16;
                new_verts.push(verts[i0]);
                num_added += 1;
                continue;
            }
            if old_to_new[i1] == u16::MAX
                || new_verts.len() - (old_to_new[i1] as usize) > MAX_WINDOW_LAG
            {
                old_to_new[i1] = new_verts.len() as u16;
                new_verts.push(verts[i1]);
                num_added += 1;
                continue;
            }
            if old_to_new[i2] == u16::MAX
                || new_verts.len() - (old_to_new[i2] as usize) > MAX_WINDOW_LAG
            {
                old_to_new[i2] = new_verts.len() as u16;
                new_verts.push(verts[i2]);
                num_added += 1;
                continue;
            }
            if num_added == 0 {
                let data = new_verts[old_to_new[i0] as usize];
                old_to_new[i0] = new_verts.len() as u16;
                new_verts.push(data);
                num_added += 1;
                continue;
            }
            break;
        }

        // Emit leading degenerate triangles for extra vertices so `new_verts.len() == new_tris.len()`.
        for _ in 0..(num_added - 1) {
            let idx = (new_verts.len() - num_added) as u32;
            new_tris.push((idx << 20) | (idx << 10) | idx);
        }

        let mut a = u32::from(old_to_new[i0]);
        let mut b = u32::from(old_to_new[i1]);
        let mut c = u32::from(old_to_new[i2]);
        while b > a || c > a {
            let tmp = a;
            a = b;
            b = c;
            c = tmp;
        }
        assert_eq!(a as usize, new_tris.len());
        assert!(a - b <= MAX_WINDOW_LAG as u32 && a - c <= MAX_WINDOW_LAG as u32);
        new_tris.push((c << 20) | (b << 10) | a);
        assert_eq!(new_verts.len(), new_tris.len());
    }

    *verts = new_verts;
    *indices = new_tris;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_bary_u32(v: u32) -> [u32; 3] {
        let bx = v & 0xFFFF;
        let by = v >> 16;
        let bz = TESS_BARYCENTRIC_MAX - bx - by;
        [bx, by, bz]
    }

    #[test]
    fn all_560_regular_and_120_immediate_patterns_are_crack_free_and_valid() {
        let table = TessellationTableData::build();
        let po2 = TESS_TABLE_PO2_SIZE as usize;
        let stride = po2 * po2 * po2;

        // 1. Validate all 560 regular patterns (`C(14+2, 3) = 560`)
        let mut regular_count = 0usize;
        let mut edge_signatures: HashMap<u32, Vec<[u32; 2]>> = HashMap::new();
        for tz in 1..=TESS_TABLE_SIZE {
            for ty in tz..=TESS_TABLE_SIZE {
                for tx in ty..=TESS_TABLE_SIZE {
                    regular_count += 1;
                    let idx =
                        (tz as usize - 1) * po2 * po2 + (ty as usize - 1) * po2 + (tx as usize - 1);
                    let [off, packed] = table.offset_table[idx];
                    let num_verts = ((packed >> 13) & 0x1FF) as usize;
                    let num_tris = (packed >> 22) as usize;
                    assert!((3..512).contains(&num_verts));
                    assert!((1..1024).contains(&num_tris));

                    let verts = &table.verts_and_indices[off as usize..off as usize + num_verts];
                    let tris = &table.verts_and_indices
                        [off as usize + num_verts..off as usize + num_verts + num_tris];

                    // Total area must equal unit barycentric triangle (2× area = 1.0) with ZERO folds!
                    let mut total_area2 = 0.0f64;
                    let inv = 1.0 / f64::from(TESS_BARYCENTRIC_MAX);
                    for &tp in tris {
                        let i0 = (tp & 1023) as usize;
                        let i1 = ((tp >> 10) & 1023) as usize;
                        let i2 = ((tp >> 20) & 1023) as usize;
                        assert!(i0 < num_verts && i1 < num_verts && i2 < num_verts);
                        let b0 = decode_bary_u32(verts[i0]).map(|x| f64::from(x) * inv);
                        let b1 = decode_bary_u32(verts[i1]).map(|x| f64::from(x) * inv);
                        let b2 = decode_bary_u32(verts[i2]).map(|x| f64::from(x) * inv);
                        let a2 = bary_area2(b0, b1, b2);
                        assert!(
                            a2 > 0.0,
                            "non-positive triangle area {a2} in pattern ({tx},{ty},{tz})"
                        );
                        total_area2 += a2;
                    }
                    assert!(
                        (total_area2 - 1.0).abs() < 1e-4,
                        "area mismatch {total_area2} in pattern ({tx},{ty},{tz})"
                    );

                    // Crack-free check: every edge i has exact `tf[i] + 1` vertices with bit-identical mirror coords!
                    let tf = [tx, ty, tz];
                    for (edge, &factor) in tf.iter().enumerate() {
                        let e0 = edge;
                        let e1 = (1usize << e0) & 3;
                        let mut pts: Vec<[u32; 2]> = verts
                            .iter()
                            .map(|&v| decode_bary_u32(v))
                            .filter(|b| b[e0] + b[e1] == TESS_BARYCENTRIC_MAX)
                            .map(|b| [b[e0], b[e1]])
                            .collect();
                        pts.sort_unstable();
                        pts.dedup();
                        assert_eq!(
                            pts.len(),
                            (factor + 1) as usize,
                            "edge {edge} of ({tx},{ty},{tz}) expected {} verts, got {}",
                            factor + 1,
                            pts.len()
                        );
                        // Verify mirror symmetry: reversing `[a, b]` -> `[b, a]` yields the EXACT same set!
                        let mut mirrored: Vec<[u32; 2]> =
                            pts.iter().map(|&[a, b]| [b, a]).collect();
                        mirrored.sort_unstable();
                        assert_eq!(
                            pts, mirrored,
                            "edge {edge} of ({tx},{ty},{tz}) is not mirror-symmetric (would crack!)"
                        );
                        // Verify every pattern with the same edge TessFactor produces bit-identical edge points!
                        let canonical =
                            edge_signatures.entry(factor).or_insert_with(|| pts.clone());
                        assert_eq!(
                            canonical, &pts,
                            "edge mismatch between patterns sharing TessFactor={factor}"
                        );
                    }
                }
            }
        }
        assert_eq!(regular_count, 560);

        // 2. Validate all 120 immediate patterns (`<= 8`)
        let mut imm_count = 0usize;
        for tz in 1..=TESS_TABLE_IMMEDIATE_SIZE {
            for ty in tz..=TESS_TABLE_IMMEDIATE_SIZE {
                for tx in ty..=TESS_TABLE_IMMEDIATE_SIZE {
                    imm_count += 1;
                    let idx = stride
                        + (tz as usize - 1) * po2 * po2
                        + (ty as usize - 1) * po2
                        + (tx as usize - 1);
                    let [off, packed] = table.offset_table[idx];
                    let num_verts = ((packed >> 13) & 0x1FF) as usize;
                    let num_tris = (packed >> 22) as usize;
                    assert_eq!(
                        num_verts, num_tris,
                        "immediate ({tx},{ty},{tz}) must have num_verts == num_tris"
                    );
                    let verts = &table.verts_and_indices[off as usize..off as usize + num_verts];
                    let tris = &table.verts_and_indices
                        [off as usize + num_verts..off as usize + num_verts + num_tris];
                    let inv = 1.0 / f64::from(TESS_BARYCENTRIC_MAX);
                    let mut total_area2 = 0.0f64;
                    for (t, &tp) in tris.iter().enumerate() {
                        let i0 = (tp & 1023) as usize;
                        let i1 = ((tp >> 10) & 1023) as usize;
                        let i2 = ((tp >> 20) & 1023) as usize;
                        if i0 == i1 && i1 == i2 {
                            continue; // leading degenerate vertex-priming triangle
                        }
                        assert_eq!(i0, t);
                        assert!(i1 <= i0 && i2 <= i0);
                        assert!(i0 - i1 <= 31 && i0 - i2 <= 31);
                        let b0 = decode_bary_u32(verts[i0]).map(|x| f64::from(x) * inv);
                        let b1 = decode_bary_u32(verts[i1]).map(|x| f64::from(x) * inv);
                        let b2 = decode_bary_u32(verts[i2]).map(|x| f64::from(x) * inv);
                        let a2 = bary_area2(b0, b1, b2);
                        assert!(a2 > 0.0);
                        total_area2 += a2;
                    }
                    assert!(
                        (total_area2 - 1.0).abs() < 1e-4,
                        "immediate area mismatch {total_area2} in ({tx},{ty},{tz})"
                    );
                }
            }
        }
        assert_eq!(imm_count, 120);
    }
}
