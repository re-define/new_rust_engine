//! Regular (560) & Immediate (120) table assembly, edge quantization, and 32-lane FIFO cache packing.

use super::remesh::{build_remeshed_patch, build_uniform_patch};
use super::{
    TESS_BARYCENTRIC_MAX, TESS_TABLE_IMMEDIATE_SIZE, TESS_TABLE_PO2_SIZE, TESS_TABLE_SIZE,
    TessellationTableData,
};
use std::collections::HashMap;
use std::sync::OnceLock;

const CACHE_WINDOW_SIZE: usize = 32;

/// UE6 `TessellationTable.cpp` simulated-annealing FIFO cache weights.
const CACHE_WEIGHT_TABLE: [i32; CACHE_WINDOW_SIZE] = [
    577, 616, 641, 512, 614, 635, 478, 651, 65, 213, 719, 490, 213, 726, 863, 745, 172, 939, 805,
    885, 958, 1208, 1319, 1318, 1475, 1779, 2342, 159, 2307, 1998, 1211, 932,
];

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
    let mut index =
        (tf[2] as usize - 1) * po2 * po2 + (tf[1] as usize - 1) * po2 + (tf[0] as usize - 1);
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
                    + score_vertex(
                        ((packed >> 10) & 1023) as usize,
                        &old_to_new,
                        new_verts.len(),
                    )
                    + score_vertex(
                        ((packed >> 20) & 1023) as usize,
                        &old_to_new,
                        new_verts.len(),
                    );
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
