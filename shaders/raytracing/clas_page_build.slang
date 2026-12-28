// Per-Page NV CLAS GPU Preparation, Compaction Planning & Eviction Clearing.
//
// Builds compacted hardware Triangle Cluster Acceleration Structures directly from resident
// `.ndag` v13 64 KiB Root / 128 KiB Streaming pages in VRAM with ZERO vertex duplication:
//   1. `cs_clas_clear_pages`: zeros 512-entry `clas_bda` slices for evicted pages.
//   2. `cs_clas_prepare`: 1 workgroup (64 threads) per installed cluster -> skips voxel clusters,
//      packs 4-byte padded `.ndag` triangles into a tight 3-byte `u8` stream (4 tris -> 3 uints,
//      zero byte races), and writes 64B `VkClusterAccelerationStructureBuildTriangleClusterInfoNV`
//      with `clusterID = packed_page_cluster` and `vertexBuffer` pointing straight into the page!
//   3. `cs_clas_plan_move`: scans exact `dst_sizes[0..count]` aligned to `cluster_align`,
//      bumps the active `ClasArena` slab cursor (32-bit block units), writes `MoveObjectsInfo`
//      + compacted destination BDAs, and publishes final `clas_bda`s into `root/stream_clas_bda`.

import core.common;

struct ClasClusterJob {
    uint64_t page_bda;
    uint packed_cluster; // (is_root << 31) | (phys_slot << 9) | local_c
    uint _pad0;
};

// Matches `VkClusterAccelerationStructureBuildTriangleClusterInfoNV` (64 B).
struct NvTriangleClusterInfo {
    uint id;
    uint flags;
    uint counts;
    uint geometry;
    uint strides0; // index_stride | (vertex_stride << 16)
    uint strides1; // geo_stride | (micro_stride << 16)
    uint64_t indices;
    uint64_t vertices;
    uint64_t geometry_buffer;
    uint64_t micromap;
    uint64_t micro_indices;
};

// Matches `VkClusterAccelerationStructureBuildTriangleClusterTemplateInfoNV` (72 B).
struct NvTriangleClusterTemplateInfo {
    uint id;
    uint flags;
    uint counts;
    uint geometry;
    uint strides0;
    uint strides1;
    uint64_t indices;
    uint64_t vertices;
    uint64_t geometry_buffer;
    uint64_t micromap;
    uint64_t micro_indices;
    uint64_t bounds;
};

struct ClasClearPush {
    uint64_t root_clas_bda;
    uint64_t stream_clas_bda;
    uint64_t root_tpl_bda;
    uint64_t stream_tpl_bda;
    uint64_t slots_bda; // uint[count]: (is_root << 31) | phys_slot
    uint count;
    uint _pad0;
};
[[vk::push_constant]] ConstantBuffer<ClasClearPush> pc_clear;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_clas_clear_pages(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint job_idx = gid.x;
    if (job_idx >= pc_clear.count) return;
    uint tagged = ((uint*)pc_clear.slots_bda)[job_idx];
    bool is_root = (tagged & PHYS_PAGE_ROOT_BIT) != 0u;
    uint phys_slot = tagged & 0x7FFFFFFFu;
    uint64_t clas_table = is_root ? pc_clear.root_clas_bda : pc_clear.stream_clas_bda;
    uint64_t tpl_table = is_root ? pc_clear.root_tpl_bda : pc_clear.stream_tpl_bda;
    uint64_t base = uint64_t(phys_slot) * 512ull;
    if (clas_table != 0ull) {
        for (uint c = gtid.x; c < 512u; c += 64u) {
            ((uint64_t*)clas_table)[base + uint64_t(c)] = 0ull;
        }
    }
    if (tpl_table != 0ull) {
        for (uint c = gtid.x; c < 512u; c += 64u) {
            ((uint64_t*)tpl_table)[base + uint64_t(c)] = 0ull;
        }
    }
}

struct ClasPreparePush {
    uint64_t jobs_bda;
    uint64_t tri_infos_bda;
    uint64_t target_slots_bda;
    uint64_t scratch_idx_bda;
    uint64_t counters_bda; // [0] = build_count, [1] = scratch_idx_bytes
    uint job_count;
    uint max_scratch_idx_bytes;
};
[[vk::push_constant]] ConstantBuffer<ClasPreparePush> pc_prep;

groupshared uint s_out_idx;
groupshared uint s_idx_off;
groupshared uint s_tri_cnt;
groupshared uint s_tri_off;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_clas_prepare(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint job_idx = gid.x;
    if (job_idx >= pc_prep.job_count) return;
    ClasClusterJob job = ((ClasClusterJob*)pc_prep.jobs_bda)[job_idx];
    uint64_t page_bda = job.page_bda;
    uint local_c = geomPageLocalCluster(job.packed_cluster);
    GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;

    if (gtid.x == 0u) {
        s_out_idx = 0xFFFFFFFFu;
        s_idx_off = 0u;
        s_tri_cnt = 0u;
        s_tri_off = 0u;
        if (local_c < hdr.cluster_count && hdr.vertices_off != 0u && hdr.triangles_off != 0u) {
            GpuMeshlet m = ((GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off)))[local_c];
            uint vc = meshletVertexCount(m);
            uint tc = meshletTriangleCount(m);
            if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0u && vc > 0u && tc > 0u && vc <= DAG_MAX_VERTICES && tc <= DAG_MAX_TRIANGLES) {
                uint quads = (tc + 3u) >> 2u;
                uint bytes = quads * 12u;
                uint* counters = (uint*)pc_prep.counters_bda;
                uint idx_off;
                InterlockedAdd(counters[1], bytes, idx_off);
                if (idx_off + bytes <= pc_prep.max_scratch_idx_bytes) {
                    uint out_idx;
                    InterlockedAdd(counters[0], 1u, out_idx);
                    s_out_idx = out_idx;
                    s_idx_off = idx_off;
                    s_tri_cnt = tc;
                    s_tri_off = meshletTriangleOffset(m);

                    NvTriangleClusterInfo info;
                    info.id = job.packed_cluster;
                    info.flags = 0u;
                    info.counts = tc | (vc << 9u) | (1u << 24u) | (1u << 28u);
                    info.geometry = 4u << 29u; // VK_CLUSTER_ACCELERATION_STRUCTURE_GEOMETRY_OPAQUE_BIT_NV
                    info.strides0 = 1u | (24u << 16u); // 1B u8 index stride, 24B GpuVertex stride
                    info.strides1 = 0u;
                    info.indices = pc_prep.scratch_idx_bda + uint64_t(idx_off);
                    info.vertices = page_bda + uint64_t(hdr.vertices_off) + uint64_t(meshletVertexOffset(m)) * 24ull;
                    info.geometry_buffer = 0ull;
                    info.micromap = 0ull;
                    info.micro_indices = 0ull;

                    ((NvTriangleClusterInfo*)pc_prep.tri_infos_bda)[out_idx] = info;
                    ((uint*)pc_prep.target_slots_bda)[out_idx] = job.packed_cluster;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (s_out_idx == 0xFFFFFFFFu) return;

    // Pack 4 padded uint32 triangles ([i0|i1<<8|i2<<16]) into 3 aligned uint32 words (12 tight u8 bytes).
    uint quads = (s_tri_cnt + 3u) >> 2u;
    uint* src_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint* dst_words = (uint*)(pc_prep.scratch_idx_bda + uint64_t(s_idx_off));
    for (uint q = gtid.x; q < quads; q += 64u) {
        uint tbase = q * 4u;
        uint p0 = (tbase + 0u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 0u] : 0u;
        uint p1 = (tbase + 1u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 1u] : 0u;
        uint p2 = (tbase + 2u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 2u] : 0u;
        uint p3 = (tbase + 3u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 3u] : 0u;

        uint b0  = p0 & 0xFFu;
        uint b1  = (p0 >> 8u) & 0xFFu;
        uint b2  = (p0 >> 16u) & 0xFFu;
        uint b3  = p1 & 0xFFu;
        uint b4  = (p1 >> 8u) & 0xFFu;
        uint b5  = (p1 >> 16u) & 0xFFu;
        uint b6  = p2 & 0xFFu;
        uint b7  = (p2 >> 8u) & 0xFFu;
        uint b8  = (p2 >> 16u) & 0xFFu;
        uint b9  = p3 & 0xFFu;
        uint b10 = (p3 >> 8u) & 0xFFu;
        uint b11 = (p3 >> 16u) & 0xFFu;

        dst_words[q * 3u + 0u] = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
        dst_words[q * 3u + 1u] = b4 | (b5 << 8u) | (b6 << 16u) | (b7 << 24u);
        dst_words[q * 3u + 2u] = b8 | (b9 << 8u) | (b10 << 16u) | (b11 << 24u);
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_clas_prepare_templates(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint job_idx = gid.x;
    if (job_idx >= pc_prep.job_count) return;
    ClasClusterJob job = ((ClasClusterJob*)pc_prep.jobs_bda)[job_idx];
    uint64_t page_bda = job.page_bda;
    uint local_c = geomPageLocalCluster(job.packed_cluster);
    GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;

    if (gtid.x == 0u) {
        s_out_idx = 0xFFFFFFFFu;
        s_idx_off = 0u;
        s_tri_cnt = 0u;
        s_tri_off = 0u;
        if (local_c < hdr.cluster_count
            && hdr.vertices_off != 0u
            && hdr.skin_verts_off != 0u
            && hdr.triangles_off != 0u)
        {
            GpuMeshlet m = ((GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off)))[local_c];
            uint vc = meshletVertexCount(m);
            uint tc = meshletTriangleCount(m);
            if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0u && vc > 0u && tc > 0u && vc <= 128u && tc <= 128u) {
                uint quads = (tc + 3u) >> 2u;
                uint bytes = quads * 12u;
                uint* counters = (uint*)pc_prep.counters_bda;
                uint idx_off;
                InterlockedAdd(counters[1], bytes, idx_off);
                if (idx_off + bytes <= pc_prep.max_scratch_idx_bytes) {
                    uint out_idx;
                    InterlockedAdd(counters[0], 1u, out_idx);
                    s_out_idx = out_idx;
                    s_idx_off = idx_off;
                    s_tri_cnt = tc;
                    s_tri_off = meshletTriangleOffset(m);

                    NvTriangleClusterTemplateInfo info;
                    // `VkClusterAccelerationStructureInstantiateClusterInfoNV::clusterIdOffset` adds to
                    // `template.clusterID`; keep template ID 0 so instantiated ID equals `ii.id` (`c_local`).
                    info.id = 0u;
                    info.flags = 0u;
                    info.counts = tc | (vc << 9u) | (1u << 24u) | (1u << 28u);
                    info.geometry = 4u << 29u; // VK_CLUSTER_ACCELERATION_STRUCTURE_GEOMETRY_OPAQUE_BIT_NV
                    info.strides0 = 1u | (24u << 16u);
                    info.strides1 = 0u;
                    info.indices = pc_prep.scratch_idx_bda + uint64_t(idx_off);
                    info.vertices = page_bda + uint64_t(hdr.vertices_off) + uint64_t(meshletVertexOffset(m)) * 24ull;
                    info.geometry_buffer = 0ull;
                    info.micromap = 0ull;
                    info.micro_indices = 0ull;
                    info.bounds = 0ull; // Unconstrained bounds for arbitrary runtime skin/wind deformation

                    ((NvTriangleClusterTemplateInfo*)pc_prep.tri_infos_bda)[out_idx] = info;
                    ((uint*)pc_prep.target_slots_bda)[out_idx] = job.packed_cluster;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (s_out_idx == 0xFFFFFFFFu) return;

    uint quads = (s_tri_cnt + 3u) >> 2u;
    uint* src_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint* dst_words = (uint*)(pc_prep.scratch_idx_bda + uint64_t(s_idx_off));
    for (uint q = gtid.x; q < quads; q += 64u) {
        uint tbase = q * 4u;
        uint p0 = (tbase + 0u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 0u] : 0u;
        uint p1 = (tbase + 1u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 1u] : 0u;
        uint p2 = (tbase + 2u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 2u] : 0u;
        uint p3 = (tbase + 3u < s_tri_cnt) ? src_tris[s_tri_off + tbase + 3u] : 0u;

        uint b0  = p0 & 0xFFu;
        uint b1  = (p0 >> 8u) & 0xFFu;
        uint b2  = (p0 >> 16u) & 0xFFu;
        uint b3  = p1 & 0xFFu;
        uint b4  = (p1 >> 8u) & 0xFFu;
        uint b5  = (p1 >> 16u) & 0xFFu;
        uint b6  = p2 & 0xFFu;
        uint b7  = (p2 >> 8u) & 0xFFu;
        uint b8  = (p2 >> 16u) & 0xFFu;
        uint b9  = p3 & 0xFFu;
        uint b10 = (p3 >> 8u) & 0xFFu;
        uint b11 = (p3 >> 16u) & 0xFFu;

        dst_words[q * 3u + 0u] = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
        dst_words[q * 3u + 1u] = b4 | (b5 << 8u) | (b6 << 16u) | (b7 << 24u);
        dst_words[q * 3u + 2u] = b8 | (b9 << 8u) | (b10 << 16u) | (b11 << 24u);
    }
}

struct ClasPlanMovePush {
    uint64_t counters_bda;        // [0] = build_count
    uint64_t tmp_addrs_bda;       // uint64_t[count] from IMPLICIT build
    uint64_t tmp_sizes_bda;       // uint32_t[count] exact compacted sizes from IMPLICIT build
    uint64_t target_slots_bda;    // uint32_t[count] packed_page_cluster
    uint64_t move_srcs_bda;       // MoveObjectsInfo (uint64_t)[count]
    uint64_t move_dsts_bda;       // uint64_t[count] dstAddresses for MOVE_OBJECTS
    uint64_t root_clas_bda;       // global RootPage CLAS BDA table
    uint64_t stream_clas_bda;     // global StreamingPage CLAS BDA table
    uint64_t slab_cursor_bda;     // uint32_t[1]: current cursor in `align`-byte blocks
    uint64_t readback_cursor_bda; // uint32_t[1]: GpuToCpu slot readback of slab cursor
    uint64_t slab_base_bda;       // aligned base BDA of active ClasArena slab
    uint slab_capacity_blocks;    // max capacity in `align`-byte blocks
    uint align_bytes;             // clusterByteAlignment (power of two, e.g. 256)
};
[[vk::push_constant]] ConstantBuffer<ClasPlanMovePush> pc_move;

groupshared uint s_wave_blk[32];
groupshared uint s_wave_mv[32];
groupshared uint s_running_blocks;
groupshared uint s_move_count;
groupshared uint s_max_end_block;

[shader("compute")]
[numthreads(256, 1, 1)]
void cs_clas_plan_move(uint3 gtid : SV_GroupThreadID) {
    uint tid = gtid.x;
    uint count = ((uint*)pc_move.counters_bda)[0];
    uint align = max(pc_move.align_bytes, 128u);
    uint wave_size = WaveGetLaneCount();
    uint wave_idx = tid / wave_size;
    uint num_waves = (256u + wave_size - 1u) / wave_size;
    bool is_last_lane = (WaveGetLaneIndex() == wave_size - 1u);

    if (tid == 0u) {
        uint base = ((uint*)pc_move.slab_cursor_bda)[0];
        s_running_blocks = base;
        s_move_count = 0u;
        s_max_end_block = base;
    }
    GroupMemoryBarrierWithGroupSync();

    if (count == 0u) {
        if (tid == 0u && pc_move.readback_cursor_bda != 0ull) {
            ((uint*)pc_move.readback_cursor_bda)[0] = s_running_blocks;
        }
        return;
    }

    // Chunked subgroup exclusive prefix sum (256 items/chunk): compact ONLY valid
    // non-overflow moves (`dst_block + blocks <= slab_capacity_blocks`) so `MOVE_OBJECTS`
    // (`noMoveOverlap = true`) never aliases `src_addr`, and overflowed slots publish `0ull`.
    uint chunks = (count + 255u) >> 8u;
    for (uint ch = 0u; ch < chunks; ++ch) {
        uint idx = ch * 256u + tid;
        uint blocks = 0u;
        if (idx < count) {
            uint sz = ((uint*)pc_move.tmp_sizes_bda)[idx];
            blocks = (sz + align - 1u) / align;
        }
        uint excl_blk = WavePrefixSum(blocks);
        if (is_last_lane) s_wave_blk[wave_idx] = excl_blk + blocks;
        GroupMemoryBarrierWithGroupSync();

        uint carry_blk = 0u;
        for (uint w = 0u; w < wave_idx; ++w) carry_blk += s_wave_blk[w];
        uint chunk_blk_total = carry_blk;
        for (uint w = wave_idx; w < num_waves; ++w) chunk_blk_total += s_wave_blk[w];

        uint chunk_base = s_running_blocks;
        uint dst_block = chunk_base + carry_blk + excl_blk;
        bool valid_move = (idx < count) && (blocks > 0u)
            && (dst_block <= pc_move.slab_capacity_blocks)
            && (blocks <= pc_move.slab_capacity_blocks - dst_block);

        uint mv_bit = valid_move ? 1u : 0u;
        uint excl_mv = WavePrefixSum(mv_bit);
        if (is_last_lane) s_wave_mv[wave_idx] = excl_mv + mv_bit;
        GroupMemoryBarrierWithGroupSync();

        uint carry_mv = 0u;
        for (uint w = 0u; w < wave_idx; ++w) carry_mv += s_wave_mv[w];
        uint chunk_mv_total = carry_mv;
        for (uint w = wave_idx; w < num_waves; ++w) chunk_mv_total += s_wave_mv[w];

        uint move_base = s_move_count;
        uint64_t dst_addr = 0ull;
        if (valid_move) {
            uint out_idx = move_base + carry_mv + excl_mv;
            uint64_t src_addr = ((uint64_t*)pc_move.tmp_addrs_bda)[idx];
            dst_addr = pc_move.slab_base_bda + uint64_t(dst_block) * uint64_t(align);
            ((uint64_t*)pc_move.move_srcs_bda)[out_idx] = src_addr;
            ((uint64_t*)pc_move.move_dsts_bda)[out_idx] = dst_addr;
            InterlockedMax(s_max_end_block, dst_block + blocks);
        }

        if (idx < count) {
            uint packed = ((uint*)pc_move.target_slots_bda)[idx];
            bool is_root = (packed & PHYS_PAGE_ROOT_BIT) != 0u;
            uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
            uint local_c = geomPageLocalCluster(packed);
            uint64_t table = is_root ? pc_move.root_clas_bda : pc_move.stream_clas_bda;
            if (table != 0ull) {
                ((uint64_t*)table)[uint64_t(phys_slot) * 512ull + uint64_t(local_c)] = dst_addr;
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (tid == 0u) {
            s_running_blocks = chunk_base + chunk_blk_total;
            s_move_count = move_base + chunk_mv_total;
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (tid == 0u) {
        ((uint*)pc_move.counters_bda)[0] = s_move_count;
        ((uint*)pc_move.slab_cursor_bda)[0] = s_max_end_block;
        if (pc_move.readback_cursor_bda != 0ull) {
            ((uint*)pc_move.readback_cursor_bda)[0] = s_max_end_block;
        }
    }
}
