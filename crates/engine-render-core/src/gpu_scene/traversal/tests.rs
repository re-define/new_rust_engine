use crate::layout::{MATERIAL_BIN_COUNT, cluster_args, feedback};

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
        let width = if word as usize == SHADOW_DEMAND { 4 } else { 1 };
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

#[test]
fn adaptive_dispatch_covers_each_node_once_across_two_dimensional_rows() {
    use crate::{GpuSceneCache, layout::*};
    let fanout = DAG_FANOUT;
    let max = GpuSceneCache::MAX_BVH_QUEUE as u32;
    for budget in [0, 1, 31, 256, 2048, DAG_ROW_GROUPS] {
        let mut previous = 0;
        for count in (1..=4096).chain([max / 2 - 1, max / 2, max / 2 + 1, max - 1, max]) {
            // The producer can only increase indirect dimensions with atomics.
            let groups = budget.clamp(count.div_ceil(fanout), count);
            assert!(groups >= previous);
            previous = groups;
            let fused = (fanout * budget.min(count)).saturating_sub(count) / (fanout - 1);
            assert!(fused <= count);
            assert_eq!(fused + (count - fused).div_ceil(fanout), groups);
            let x = groups.min(DAG_ROW_GROUPS);
            let y = groups.div_ceil(DAG_ROW_GROUPS);
            assert!(x <= 65535 && y <= 65535 && x * y >= groups);
            let padded_start = fused + (groups - fused) * fanout;
            assert!((count..count + fanout).contains(&padded_start));
        }
    }
    for count in [
        DAG_TRI_LIMIT,
        GpuSceneCache::MAX_SHADOW_CLUSTERS as u32,
        GpuSceneCache::MAX_CLUSTERS as u32 / (64 / DAG_RANGE_WIDTH),
    ] {
        assert!(count > 65535);
        let x = (count - 1) % DAG_ROW_GROUPS;
        let y = (count - 1) / DAG_ROW_GROUPS;
        assert_eq!(x + y * DAG_ROW_GROUPS, count - 1);
        assert!(x < 65535 && y < 65535);
    }
}
