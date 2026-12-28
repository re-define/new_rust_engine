// GPU-Driven `.ndag` Watertight Cluster-BLAS Selection & Compaction Planning.
//
// Phase 2 & Phase 3 unified kernel:
// - `cs_blas_select`: 1 workgroup (64 threads) per dirty `(runtime_asset_id, tier)` job.
//   Scans `GpuClusterGroup[0..group_count)` for resident triangle clusters on the exact
//   watertight cut at object-space error `eff_err = min(error_threshold, min_voxel_error * 0.9999)`,
//   gathers their compacted `clas_bda`s from `root_clas_bda` / `stream_clas_bda`, and emits
//   16B `VkClusterAccelerationStructureBuildClustersBottomLevelInfoNV` records for one indirect
//   `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT_DESTINATIONS, count_address)` hardware call!
// - `cs_blas_plan_move`: compacts the built Cluster-BLASes into the persistent `BlasArena` slab
//   via `MOVE_OBJECTS (ClustersBottomLevel)` and publishes final `blas_bda`s into
//   `asset_blas_table_bda[asset_slot]`.

import core.common;

struct BlasSelectJob {
    uint64_t asset_desc_bda;
    uint asset_slot;        // base destination slot in `asset_blas_table_bda` (aid * 3 + tier)
    float error_threshold;  // object-space cut error (0.0 = finest resident cut)
    float min_voxel_error;  // +INF if no voxel clusters; otherwise clamps eff_err below voxel cut
    uint write_count;       // 1 for normal tier, 3 for single-LOD mirror (writes slot..slot+3)
};

// Matches `VkClusterAccelerationStructureBuildClustersBottomLevelInfoNV` (16 B).
struct NvClusterBottomInfo {
    uint count;
    uint stride;
    uint64_t clusters;
};

struct BlasSelectPush {
    uint64_t jobs_bda;
    uint64_t root_table_bda;
    uint64_t stream_table_bda;
    uint64_t root_clas_bda;
    uint64_t stream_clas_bda;
    uint64_t asset_blas_table_bda;
    uint64_t blas_infos_bda;
    uint64_t blas_slots_bda;
    uint64_t cluster_refs_bda;
    uint64_t counters_bda; // [0] = blas_build_count, [1] = cluster_ref_cursor
    uint job_count;
    uint max_cluster_refs;
};
[[vk::push_constant]] ConstantBuffer<BlasSelectPush> pc_sel;

uint64_t pageBdaDirect(uint64_t root_table_bda, uint64_t stream_table_bda, uint packed) {
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    if ((packed & PHYS_PAGE_ROOT_BIT) != 0u) {
        uint64_t base = ((uint64_t*)root_table_bda)[phys_slot / GEOM_ROOT_BANK_PAGES];
        return base + uint64_t(phys_slot % GEOM_ROOT_BANK_PAGES) * uint64_t(ROOT_PAGE_BYTES);
    }
    uint64_t base = ((uint64_t*)stream_table_bda)[phys_slot / GEOM_STREAM_BANK_PAGES];
    return base + uint64_t(phys_slot % GEOM_STREAM_BANK_PAGES) * uint64_t(STREAMING_PAGE_BYTES);
}

uint64_t lookupClasBda(uint64_t root_clas_bda, uint64_t stream_clas_bda, uint packed) {
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    uint local_c = geomPageLocalCluster(packed);
    uint64_t table = ((packed & PHYS_PAGE_ROOT_BIT) != 0u) ? root_clas_bda : stream_clas_bda;
    if (table == 0ull) return 0ull;
    return ((uint64_t*)table)[uint64_t(phys_slot) * 512ull + uint64_t(local_c)];
}

groupshared uint s_lane_cnt[64];
groupshared uint s_ref_base;
groupshared uint s_out_idx;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_blas_select(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint job_idx = gid.x;
    if (job_idx >= pc_sel.job_count) return;
    uint tid = gtid.x;

    BlasSelectJob job = ((BlasSelectJob*)pc_sel.jobs_bda)[job_idx];
    GpuClusterAsset asset = *(GpuClusterAsset*)job.asset_desc_bda;
    uint g_count = asset.group_count;
    float eff_err = job.error_threshold;
    if (isfinite(job.min_voxel_error)) {
        eff_err = min(eff_err, max(0.0, job.min_voxel_error * 0.9999 - 1e-6));
    }

    // Pass 1: count watertight resident triangle clusters with valid clas_bda != 0.
    uint my_count = 0u;
    for (uint g_idx = tid; g_idx < g_count; g_idx += 64u) {
        GpuClusterGroup g = ((GpuClusterGroup*)asset.groups_bda)[g_idx];
        if (g.resident_page_cluster == PHYS_PAGE_INVALID) continue;
        if (!(g.parent_error > eff_err)) continue;
        uint packed_base = g.resident_page_cluster;
        uint64_t page_bda = pageBdaDirect(pc_sel.root_table_bda, pc_sel.stream_table_bda, packed_base);
        if (page_bda == 0ull) continue;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
        GpuMeshlet* meshlets = (GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off));
        uint c_start = geomPageLocalCluster(packed_base);
        uint c_cnt = g.count_and_page & 0xFFFFu;
        for (uint k = 0u; k < c_cnt; ++k) {
            GpuMeshlet m = meshlets[c_start + k];
            if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) continue;
            bool selected = (m.cluster_error <= eff_err) || ((m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u);
            if (!selected) continue;
            uint packed_c = (packed_base & ~0x1FFu) | ((c_start + k) & 0x1FFu);
            uint64_t clas = lookupClasBda(pc_sel.root_clas_bda, pc_sel.stream_clas_bda, packed_c);
            if (clas != 0ull) {
                my_count += 1u;
            }
        }
    }

    s_lane_cnt[tid] = my_count;
    GroupMemoryBarrierWithGroupSync();

    // Exclusive prefix sum across 64 lanes.
    for (uint off = 1u; off < 64u; off <<= 1u) {
        uint v = (tid >= off) ? s_lane_cnt[tid - off] : 0u;
        GroupMemoryBarrierWithGroupSync();
        s_lane_cnt[tid] += v;
        GroupMemoryBarrierWithGroupSync();
    }
    uint my_excl = s_lane_cnt[tid] - my_count;
    uint total = s_lane_cnt[63];

    if (tid == 0u) {
        s_out_idx = 0xFFFFFFFFu;
        s_ref_base = 0u;
        uint wcnt = max(job.write_count, 1u);
        if (total == 0u) {
            uint64_t* tbl = (uint64_t*)pc_sel.asset_blas_table_bda;
            for (uint w = 0u; w < wcnt; ++w) {
                tbl[job.asset_slot + w] = 0ull;
            }
        } else {
            uint* counters = (uint*)pc_sel.counters_bda;
            uint ref_base;
            InterlockedAdd(counters[1], total, ref_base);
            if (ref_base + total <= pc_sel.max_cluster_refs) {
                uint out_idx;
                InterlockedAdd(counters[0], 1u, out_idx);
                s_ref_base = ref_base;
                s_out_idx = out_idx;
                NvClusterBottomInfo b;
                b.count = total;
                b.stride = 8u;
                b.clusters = pc_sel.cluster_refs_bda + uint64_t(ref_base) * 8ull;
                ((NvClusterBottomInfo*)pc_sel.blas_infos_bda)[out_idx] = b;
                ((uint*)pc_sel.blas_slots_bda)[out_idx] =
                    (job.asset_slot & 0x0FFFFFFFu) | ((wcnt & 0xFu) << 28u);
            } else {
                // Zero stale BLAS slots on cluster-ref overflow so PTLAS never points to retired memory.
                uint64_t* tbl = (uint64_t*)pc_sel.asset_blas_table_bda;
                for (uint w = 0u; w < wcnt; ++w) {
                    tbl[job.asset_slot + w] = 0ull;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (s_out_idx == 0xFFFFFFFFu || my_count == 0u) return;

    // Pass 2: emit contiguous clas_bda list for this asset.
    uint write_cursor = s_ref_base + my_excl;
    uint64_t* refs = (uint64_t*)pc_sel.cluster_refs_bda;
    for (uint g_idx = tid; g_idx < g_count; g_idx += 64u) {
        GpuClusterGroup g = ((GpuClusterGroup*)asset.groups_bda)[g_idx];
        if (g.resident_page_cluster == PHYS_PAGE_INVALID) continue;
        if (!(g.parent_error > eff_err)) continue;
        uint packed_base = g.resident_page_cluster;
        uint64_t page_bda = pageBdaDirect(pc_sel.root_table_bda, pc_sel.stream_table_bda, packed_base);
        if (page_bda == 0ull) continue;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
        GpuMeshlet* meshlets = (GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off));
        uint c_start = geomPageLocalCluster(packed_base);
        uint c_cnt = g.count_and_page & 0xFFFFu;
        for (uint k = 0u; k < c_cnt; ++k) {
            GpuMeshlet m = meshlets[c_start + k];
            if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) continue;
            bool selected = (m.cluster_error <= eff_err) || ((m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u);
            if (!selected) continue;
            uint packed_c = (packed_base & ~0x1FFu) | ((c_start + k) & 0x1FFu);
            uint64_t clas = lookupClasBda(pc_sel.root_clas_bda, pc_sel.stream_clas_bda, packed_c);
            if (clas != 0ull) {
                refs[write_cursor++] = clas;
            }
        }
    }
}

struct BlasPlanMovePush {
    uint64_t counters_bda;        // [0] = blas_build_count
    uint64_t tmp_addrs_bda;       // uint64_t[count] from IMPLICIT BLAS build
    uint64_t tmp_sizes_bda;       // uint32_t[count] exact compacted sizes
    uint64_t blas_slots_bda;      // uint32_t[count] destination slot in asset_blas_table
    uint64_t move_srcs_bda;       // MoveObjectsInfo (uint64_t)[count]
    uint64_t move_dsts_bda;       // uint64_t[count] dstAddresses for MOVE_OBJECTS
    uint64_t asset_blas_table_bda;
    uint64_t slab_cursor_bda;     // uint32_t[1] in `align`-byte blocks
    uint64_t readback_cursor_bda; // uint32_t[1] GpuToCpu readback
    uint64_t slab_base_bda;
    uint slab_capacity_blocks;
    uint align_bytes;
};
[[vk::push_constant]] ConstantBuffer<BlasPlanMovePush> pc_bmove;

groupshared uint s_bwave_blk[32];
groupshared uint s_bwave_mv[32];
groupshared uint s_brunning;
groupshared uint s_bmove_count;
groupshared uint s_bmax_end;

[shader("compute")]
[numthreads(256, 1, 1)]
void cs_blas_plan_move(uint3 gtid : SV_GroupThreadID) {
    uint tid = gtid.x;
    uint count = ((uint*)pc_bmove.counters_bda)[0];
    uint align = max(pc_bmove.align_bytes, 128u);
    uint wave_size = WaveGetLaneCount();
    uint wave_idx = tid / wave_size;
    uint num_waves = (256u + wave_size - 1u) / wave_size;
    bool is_last_lane = (WaveGetLaneIndex() == wave_size - 1u);

    if (tid == 0u) {
        uint base = ((uint*)pc_bmove.slab_cursor_bda)[0];
        s_brunning = base;
        s_bmove_count = 0u;
        s_bmax_end = base;
    }
    GroupMemoryBarrierWithGroupSync();

    if (count == 0u) {
        if (tid == 0u && pc_bmove.readback_cursor_bda != 0ull) {
            ((uint*)pc_bmove.readback_cursor_bda)[0] = s_brunning;
        }
        return;
    }

    uint chunks = (count + 255u) >> 8u;
    for (uint ch = 0u; ch < chunks; ++ch) {
        uint idx = ch * 256u + tid;
        uint blocks = 0u;
        if (idx < count) {
            uint sz = ((uint*)pc_bmove.tmp_sizes_bda)[idx];
            blocks = (sz + align - 1u) / align;
        }
        uint excl_blk = WavePrefixSum(blocks);
        if (is_last_lane) s_bwave_blk[wave_idx] = excl_blk + blocks;
        GroupMemoryBarrierWithGroupSync();

        uint carry_blk = 0u;
        for (uint w = 0u; w < wave_idx; ++w) carry_blk += s_bwave_blk[w];
        uint chunk_blk_total = carry_blk;
        for (uint w = wave_idx; w < num_waves; ++w) chunk_blk_total += s_bwave_blk[w];

        uint chunk_base = s_brunning;
        uint dst_block = chunk_base + carry_blk + excl_blk;
        bool valid_move = (idx < count) && (blocks > 0u)
            && (dst_block <= pc_bmove.slab_capacity_blocks)
            && (blocks <= pc_bmove.slab_capacity_blocks - dst_block);

        uint mv_bit = valid_move ? 1u : 0u;
        uint excl_mv = WavePrefixSum(mv_bit);
        if (is_last_lane) s_bwave_mv[wave_idx] = excl_mv + mv_bit;
        GroupMemoryBarrierWithGroupSync();

        uint carry_mv = 0u;
        for (uint w = 0u; w < wave_idx; ++w) carry_mv += s_bwave_mv[w];
        uint chunk_mv_total = carry_mv;
        for (uint w = wave_idx; w < num_waves; ++w) chunk_mv_total += s_bwave_mv[w];

        uint move_base = s_bmove_count;
        uint64_t dst_addr = 0ull;
        if (valid_move) {
            uint out_idx = move_base + carry_mv + excl_mv;
            uint64_t src_addr = ((uint64_t*)pc_bmove.tmp_addrs_bda)[idx];
            dst_addr = pc_bmove.slab_base_bda + uint64_t(dst_block) * uint64_t(align);
            ((uint64_t*)pc_bmove.move_srcs_bda)[out_idx] = src_addr;
            ((uint64_t*)pc_bmove.move_dsts_bda)[out_idx] = dst_addr;
            InterlockedMax(s_bmax_end, dst_block + blocks);
        }

        if (idx < count) {
            uint packed_slot = ((uint*)pc_bmove.blas_slots_bda)[idx];
            uint slot = packed_slot & 0x0FFFFFFFu;
            uint wcnt = max(packed_slot >> 28u, 1u);
            uint64_t* tbl = (uint64_t*)pc_bmove.asset_blas_table_bda;
            for (uint w = 0u; w < wcnt; ++w) {
                tbl[slot + w] = dst_addr;
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (tid == 0u) {
            s_brunning = chunk_base + chunk_blk_total;
            s_bmove_count = move_base + chunk_mv_total;
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (tid == 0u) {
        ((uint*)pc_bmove.counters_bda)[0] = s_bmove_count;
        ((uint*)pc_bmove.slab_cursor_bda)[0] = s_bmax_end;
        if (pc_bmove.readback_cursor_bda != 0ull) {
            ((uint*)pc_bmove.readback_cursor_bda)[0] = s_bmax_end;
        }
    }
}
