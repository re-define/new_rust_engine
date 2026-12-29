use crate::layout::{MATERIAL_BIN_COUNT, cluster_args, feedback, tess};

fn reserve(occupied: &mut [bool], word: usize, width: usize, name: &str) {
    for (i, field) in occupied[word..word + width].iter_mut().enumerate() {
        assert!(!*field, "{name} overlaps word {}", word + i);
        *field = true;
    }
}

#[test]
fn indirect_dispatches_use_distinct_argument_ranges() {
    use cluster_args::*;
    let mut occupied = [false; WORD_COUNT];
    // The shader header exposes only the first record of each BVH queue.
    for &(name, word) in SLANG {
        let width = match word {
            DAG_SHADOW_NODES => 4 * BVH_LEVELS,
            TESS_SPLIT_ARGS_P1 | TESS_SPLIT_ARGS_P2 => {
                // cs_init_args writes dispatch XYZ, count and base for every
                // level, including the terminal record of cs_patch_split.
                for level in 0..=tess::MAX_PATCH_SPLIT_LEVELS {
                    let start = word + level * tess::PATCH_SPLIT_ARG_COUNT;
                    reserve(&mut occupied, start as usize, 5, name);
                }
                continue;
            }
            _ if word as usize == STAT_MAT_BIN_PIXELS_BASE => MATERIAL_BIN_COUNT,
            _ if name.starts_with("CARGS_STAT_") => 1,
            _ => 4,
        };
        reserve(&mut occupied, word as usize, width, name);
    }
    for &word in BVH_MAIN[1..].iter().chain(&BVH_RECOVERY[1..]) {
        reserve(&mut occupied, word as usize, 4, "BVH level");
    }
}

#[test]
fn feedback_retains_first_demand_and_uses_each_queue_limit() {
    use feedback::*;
    let mut packet = crate::GpuFeedbackPacket::default();
    let mut occupied = packet.raw.map(|_| false);
    for &(name, word) in SLANG {
        let width = match word as usize {
            SHADOW_DEMAND | RESAMPLE_REFLECTION => 4,
            _ => 1,
        };
        reserve(&mut occupied, word as usize, width, name);
    }
    assert_eq!(packet.shadow_pressure(), 0.);
    packet.raw[SHADOW_DEMAND..SHADOW_DEMAND + 4].copy_from_slice(&[3, 10, 8, 4]);
    packet.raw[SHADOW_RETRY] = 1;
    packet.raw[SHADOW_BRICK_LIMIT] = 8;
    packet.raw[SHADOW_TRI_LIMIT] = 16;
    assert_eq!(packet.shadow_jobs(), [3, 10, 8, 4]);
    assert_eq!(packet.shadow_pressure(), 1.25);
    packet.raw[SHADOW_TRI_LIMIT] = 4;
    assert_eq!(packet.shadow_pressure(), 2.);
}

// Compile-time guard: every 2D tiled indirect dispatch queue fits within Vulkan's 65535 Y-limit.
const _: () = {
    use crate::{GpuSceneCache, layout::*};
    assert!(DAG_ROW_GROUPS <= 65535);
    assert!((GpuSceneCache::MAX_BVH_QUEUE as u32).div_ceil(DAG_ROW_GROUPS) <= 65535);
    assert!(DAG_TRI_LIMIT.div_ceil(DAG_ROW_GROUPS) <= 65535);
    assert!((GpuSceneCache::MAX_SHADOW_CLUSTERS as u32).div_ceil(DAG_ROW_GROUPS) <= 65535);
    assert!(
        (GpuSceneCache::MAX_CLUSTERS as u32 / (64 / DAG_RANGE_WIDTH)).div_ceil(DAG_ROW_GROUPS)
            <= 65535
    );
};
