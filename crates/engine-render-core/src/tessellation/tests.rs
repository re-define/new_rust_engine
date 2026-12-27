use super::remesh::bary_area2;
use super::*;
use std::collections::HashMap;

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
                    let mut mirrored: Vec<[u32; 2]> = pts.iter().map(|&[a, b]| [b, a]).collect();
                    mirrored.sort_unstable();
                    assert_eq!(
                        pts, mirrored,
                        "edge {edge} of ({tx},{ty},{tz}) is not mirror-symmetric (would crack!)"
                    );
                    let canonical = edge_signatures.entry(factor).or_insert_with(|| pts.clone());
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
                        continue;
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
