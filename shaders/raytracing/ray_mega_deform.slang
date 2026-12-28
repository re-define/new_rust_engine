// Unified GPU-Driven Skinned & Wind MegaGeometry Pipeline (`ray_mega_deform.slang`).
//
// Replaces legacy `rigid_parts` 62-slot explosion, `SkinnedBatch`, and `wind::Pool` with ONE
// `.ndag`-native MegaGeometry pipeline shared across all skinned characters and wind foliage:
//   1. `cs_deform_select`: 1 workgroup (64 threads) per unique active pose `(aid, skin_slice, tier)`.
//      Selects the watertight resident triangle cut from `.ndag` pages with precompiled NV cluster
//      templates (`root_tpl_bda` / `stream_tpl_bda`), writes `DeformedPoseHeader` (48 B matching
//      `RayGeometry`), `DeformClusterTask`, `DeformedClusterMeta`, `NvInstantiateInfo` (32 B),
//      `NvClusterBottomInfo` (16 B), and indirect dispatch args `[inst_cluster_count, 1, 1]`.
//   2. `cs_deform_skin`: Indirect compute (`[inst_cluster_count, 1, 1]`, 128 threads/group = 1 cluster).
//      Reads bind `VertexData` + `GpuSkinVertex` directly from `.ndag` pages, performs 4-bone LBS
//      skinning (cur + prev delta + wind blend `strength`), writes 32 B `DeformedVertex`.
//   3. Hardware `INSTANTIATE_TRIANGLE_CLUSTER (IMPLICIT_DESTINATIONS, count_address)`
//   4. Hardware `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT_DESTINATIONS, count_address)`
//   5. `cs_deform_publish`: scatters built deformed Cluster-BLAS BDAs into `deform_blas_table[pose_slot]`.

import core.common;

struct DeformedPoseJob {
    uint64_t asset_desc_bda;
    uint pose_slot;
    uint skin_offset;
    uint prev_skin_offset;
    uint skin_count;
    float strength;
    float error_threshold;
    float min_voxel_error;
    uint _pad0;
};

struct DeformClusterTask {
    uint64_t page_bda;
    uint packed_cluster;
    uint vert_out_base;
    uint pose_idx;
    uint local_v_off;
    uint local_v_cnt;
    uint _pad0;
};

// 16 B hit metadata stored per instantiated cluster (read by `fetchRayTriangle` Mode 3).
struct DeformedClusterMeta {
    uint64_t page_bda;
    uint packed_cluster;
    uint vert_base;
};

// 32 B 16-byte-aligned deformed vertex (position stride = 32 B for NV Instantiate!).
struct DeformedVertex {
    float3 pos;
    uint oct_normal;
    float3 prev_delta;
    uint _pad0;
};

// 32 B header matching `RayGeometry` in `ray_coverage.slang` (Mode 3 when `clusters > 0`).
struct DeformedPoseHeader {
    uint64_t cluster_meta_bda;
    uint64_t deformed_verts_bda;
    uint64_t topology;        // unused (0ull)
    uint clusters;
    uint vertices;
};

// Matches `VkClusterAccelerationStructureInstantiateClusterInfoNV` (32 B).
struct NvInstantiateInfo {
    uint id;
    uint geometry;
    uint64_t template_addr;
    uint64_t vertices;
    uint64_t stride;
};

// Matches `VkClusterAccelerationStructureBuildClustersBottomLevelInfoNV` (16 B).
struct NvClusterBottomInfo {
    uint count;
    uint stride;
    uint64_t clusters;
};

struct DeformSlotDesc {
    uint64_t pose_headers_bda;
    uint64_t deform_blas_table_bda;
    uint64_t tasks_bda;
    uint64_t cluster_meta_bda;
    uint64_t inst_infos_bda;
    uint64_t blas_infos_bda;
    uint64_t blas_slots_bda;
    uint64_t tmp_clas_addrs_bda;
    uint64_t deformed_verts_bda;
    uint64_t counters_bda; // [0]=inst_clusters, [1]=deformed_verts, [2]=blas_builds, [3]=pad, [4..6]=dispatch_xyz
    uint max_inst_clusters;
    uint max_deformed_verts;
    uint max_poses;
    uint _pad0;
};

struct DeformSelectPush {
    uint64_t slot_desc_bda;
    uint64_t jobs_bda;
    uint64_t root_table_bda;
    uint64_t stream_table_bda;
    uint64_t root_tpl_bda;
    uint64_t stream_tpl_bda;
    uint job_count;
    uint _pad0;
};
[[vk::push_constant]] ConstantBuffer<DeformSelectPush> pc_dsel;

uint64_t deformPageBda(uint64_t root_table_bda, uint64_t stream_table_bda, uint packed) {
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    if ((packed & PHYS_PAGE_ROOT_BIT) != 0u) {
        uint64_t base = ((uint64_t*)root_table_bda)[phys_slot / GEOM_ROOT_BANK_PAGES];
        return base + uint64_t(phys_slot % GEOM_ROOT_BANK_PAGES) * uint64_t(ROOT_PAGE_BYTES);
    }
    uint64_t base = ((uint64_t*)stream_table_bda)[phys_slot / GEOM_STREAM_BANK_PAGES];
    return base + uint64_t(phys_slot % GEOM_STREAM_BANK_PAGES) * uint64_t(STREAMING_PAGE_BYTES);
}

uint64_t lookupTplBda(uint64_t root_tpl_bda, uint64_t stream_tpl_bda, uint packed) {
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    uint local_c = geomPageLocalCluster(packed);
    uint64_t table = ((packed & PHYS_PAGE_ROOT_BIT) != 0u) ? root_tpl_bda : stream_tpl_bda;
    if (table == 0ull) return 0ull;
    return ((uint64_t*)table)[uint64_t(phys_slot) * 512ull + uint64_t(local_c)];
}

groupshared uint s_dc[64];
groupshared uint s_dv[64];
groupshared uint s_cbase;
groupshared uint s_vbase;
groupshared uint s_valid;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_deform_select(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint job_idx = gid.x;
    uint tid = gtid.x;
    DeformSlotDesc desc = *(DeformSlotDesc*)pc_dsel.slot_desc_bda;
    if (job_idx == 0u && tid == 0u) {
        uint* c = (uint*)desc.counters_bda;
        c[5] = 1u;
        c[6] = 1u;
    }
    if (job_idx >= pc_dsel.job_count) return;

    DeformedPoseJob job = ((DeformedPoseJob*)pc_dsel.jobs_bda)[job_idx];
    GpuClusterAsset asset = *(GpuClusterAsset*)job.asset_desc_bda;
    uint g_count = asset.group_count;
    float eff_err = job.error_threshold;
    if (isfinite(job.min_voxel_error)) {
        eff_err = min(eff_err, max(0.0, job.min_voxel_error * 0.9999 - 1e-6));
    }

    // Pass 1: count selected triangle clusters and vertices for this pose.
    uint my_c = 0u;
    uint my_v = 0u;
    for (uint g_idx = tid; g_idx < g_count; g_idx += 64u) {
        GpuClusterGroup g = ((GpuClusterGroup*)asset.groups_bda)[g_idx];
        if (g.resident_page_cluster == PHYS_PAGE_INVALID) continue;
        if (!(g.parent_error > eff_err)) continue;
        uint packed_base = g.resident_page_cluster;
        uint64_t page_bda = deformPageBda(pc_dsel.root_table_bda, pc_dsel.stream_table_bda, packed_base);
        if (page_bda == 0ull) continue;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
        if (hdr.skin_verts_off == 0u || hdr.vertices_off == 0u) continue;
        GpuMeshlet* meshlets = (GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off));
        uint c_start = geomPageLocalCluster(packed_base);
        uint c_cnt = g.count_and_page & 0xFFFFu;
        for (uint k = 0u; k < c_cnt; ++k) {
            GpuMeshlet m = meshlets[c_start + k];
            if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) continue;
            bool selected = (m.cluster_error <= eff_err) || ((m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u);
            if (!selected) continue;
            uint vc = meshletVertexCount(m);
            if (vc == 0u || vc > 128u) continue;
            uint packed_c = (packed_base & ~0x1FFu) | ((c_start + k) & 0x1FFu);
            if (lookupTplBda(pc_dsel.root_tpl_bda, pc_dsel.stream_tpl_bda, packed_c) != 0ull) {
                my_c += 1u;
                my_v += vc;
            }
        }
    }

    s_dc[tid] = my_c;
    s_dv[tid] = my_v;
    GroupMemoryBarrierWithGroupSync();

    for (uint off = 1u; off < 64u; off <<= 1u) {
        uint vc = (tid >= off) ? s_dc[tid - off] : 0u;
        uint vv = (tid >= off) ? s_dv[tid - off] : 0u;
        GroupMemoryBarrierWithGroupSync();
        s_dc[tid] += vc;
        s_dv[tid] += vv;
        GroupMemoryBarrierWithGroupSync();
    }
    uint excl_c = s_dc[tid] - my_c;
    uint excl_v = s_dv[tid] - my_v;
    uint total_c = s_dc[63];
    uint total_v = s_dv[63];

    if (tid == 0u) {
        s_valid = 0u;
        s_cbase = 0u;
        s_vbase = 0u;
        ((uint64_t*)desc.deform_blas_table_bda)[job.pose_slot] = 0ull;
        if (total_c > 0u && total_v > 0u) {
            uint* counters = (uint*)desc.counters_bda;
            // Bounded CAS reservations prevent any overflow from leaving unwritten holes
            // in `tasks[]`, `inst_infos[]`, or `blas_infos[]` read by indirect NV builds.
            uint vbase = 0u;
            bool ok = false;
            uint cur_v = counters[1];
            while (cur_v + total_v <= desc.max_deformed_verts) {
                uint prev_v;
                InterlockedCompareExchange(counters[1], cur_v, cur_v + total_v, prev_v);
                if (prev_v == cur_v) {
                    vbase = cur_v;
                    ok = true;
                    break;
                }
                cur_v = prev_v;
            }
            uint cbase = 0u;
            if (ok) {
                ok = false;
                uint cur_c = counters[0];
                while (cur_c + total_c <= desc.max_inst_clusters) {
                    uint prev_c;
                    InterlockedCompareExchange(counters[0], cur_c, cur_c + total_c, prev_c);
                    if (prev_c == cur_c) {
                        cbase = cur_c;
                        ok = true;
                        break;
                    }
                    cur_c = prev_c;
                }
            }
            if (ok) {
                uint blas_out = 0u;
                bool blas_ok = false;
                uint cur_b = counters[2];
                while (cur_b < desc.max_poses) {
                    uint prev_b;
                    InterlockedCompareExchange(counters[2], cur_b, cur_b + 1u, prev_b);
                    if (prev_b == cur_b) {
                        blas_out = cur_b;
                        blas_ok = true;
                        break;
                    }
                    cur_b = prev_b;
                }
                if (blas_ok) {
                    InterlockedMax(counters[4], cbase + total_c);
                    s_valid = 1u;
                    s_cbase = cbase;
                    s_vbase = vbase;

                    DeformedPoseHeader ph;
                    ph.cluster_meta_bda = desc.cluster_meta_bda + uint64_t(cbase) * 16ull;
                    ph.deformed_verts_bda = desc.deformed_verts_bda;
                    ph.topology = 0ull;
                    ph.clusters = total_c;
                    ph.vertices = desc.max_deformed_verts;
                    ((DeformedPoseHeader*)desc.pose_headers_bda)[job.pose_slot] = ph;

                    NvClusterBottomInfo bi;
                    bi.count = total_c;
                    bi.stride = 8u;
                    bi.clusters = desc.tmp_clas_addrs_bda + uint64_t(cbase) * 8ull;
                    ((NvClusterBottomInfo*)desc.blas_infos_bda)[blas_out] = bi;
                    ((uint*)desc.blas_slots_bda)[blas_out] = job.pose_slot;
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (s_valid == 0u || my_c == 0u) return;

    // Pass 2: emit cluster skinning tasks, hit metadata, and NV InstantiateClusterInfo records.
    uint c_local = excl_c;
    uint v_cursor = s_vbase + excl_v;
    DeformClusterTask* tasks = (DeformClusterTask*)desc.tasks_bda;
    DeformedClusterMeta* metas = (DeformedClusterMeta*)desc.cluster_meta_bda;
    NvInstantiateInfo* insts = (NvInstantiateInfo*)desc.inst_infos_bda;

    for (uint g_idx = tid; g_idx < g_count; g_idx += 64u) {
        GpuClusterGroup g = ((GpuClusterGroup*)asset.groups_bda)[g_idx];
        if (g.resident_page_cluster == PHYS_PAGE_INVALID) continue;
        if (!(g.parent_error > eff_err)) continue;
        uint packed_base = g.resident_page_cluster;
        uint64_t page_bda = deformPageBda(pc_dsel.root_table_bda, pc_dsel.stream_table_bda, packed_base);
        if (page_bda == 0ull) continue;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
        if (hdr.skin_verts_off == 0u || hdr.vertices_off == 0u) continue;
        GpuMeshlet* meshlets = (GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off));
        uint c_start = geomPageLocalCluster(packed_base);
        uint c_cnt = g.count_and_page & 0xFFFFu;
        for (uint k = 0u; k < c_cnt; ++k) {
            GpuMeshlet m = meshlets[c_start + k];
            if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) continue;
            bool selected = (m.cluster_error <= eff_err) || ((m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u);
            if (!selected) continue;
            uint vc = meshletVertexCount(m);
            if (vc == 0u || vc > 128u) continue;
            uint packed_c = (packed_base & ~0x1FFu) | ((c_start + k) & 0x1FFu);
            uint64_t tpl = lookupTplBda(pc_dsel.root_tpl_bda, pc_dsel.stream_tpl_bda, packed_c);
            if (tpl == 0ull) continue;

            uint global_c = s_cbase + c_local;

            DeformClusterTask t;
            t.page_bda = page_bda;
            t.packed_cluster = packed_c;
            t.vert_out_base = v_cursor;
            t.pose_idx = job_idx;
            t.local_v_off = meshletVertexOffset(m);
            t.local_v_cnt = vc;
            t._pad0 = 0u;
            tasks[global_c] = t;

            DeformedClusterMeta cm;
            cm.page_bda = page_bda;
            cm.packed_cluster = packed_c;
            cm.vert_base = v_cursor;
            metas[global_c] = cm;

            NvInstantiateInfo ii;
            ii.id = c_local; // 0-based index into this pose's `cluster_meta_bda` slice!
            ii.geometry = 0u;
            ii.template_addr = tpl;
            ii.vertices = desc.deformed_verts_bda + uint64_t(v_cursor) * 32ull;
            ii.stride = 32ull;
            insts[global_c] = ii;

            c_local += 1u;
            v_cursor += vc;
        }
    }
}

struct DeformSkinPush {
    uint64_t tasks_bda;
    uint64_t jobs_bda;
    uint64_t skins_bda;
    uint64_t deformed_verts_bda;
    uint64_t counters_bda; // [0] = inst_cluster_count (clamped to max_inst_clusters)
    uint max_inst_clusters;
    uint _pad0;
};
[[vk::push_constant]] ConstantBuffer<DeformSkinPush> pc_dskin;

[shader("compute")]
[numthreads(128, 1, 1)]
void cs_deform_skin(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint task_idx = gid.x;
    uint count = min(((uint*)pc_dskin.counters_bda)[4], pc_dskin.max_inst_clusters);
    if (task_idx >= count) return;
    DeformClusterTask task = ((DeformClusterTask*)pc_dskin.tasks_bda)[task_idx];
    uint lv = gtid.x;
    if (lv >= task.local_v_cnt) return;

    GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)task.page_bda;
    uint vidx = task.local_v_off + lv;
    VertexData gv = ((VertexData*)(task.page_bda + uint64_t(hdr.vertices_off)))[vidx];
    uint4 joints;
    float4 weights;
    unpackSkinVertex(task.page_bda + uint64_t(hdr.skin_verts_off), vidx, joints, weights);

    DeformedPoseJob job = ((DeformedPoseJob*)pc_dskin.jobs_bda)[task.pose_idx];
    float3 bind = gv.pos;
    float3 normal = unpackVertexNormal(gv.oct_normal);
    float3 p = bind;
    float3 n = normal;
    float3 delta = 0.0;
    float wsum = weights.x + weights.y + weights.z + weights.w;
    if (wsum > 1e-4) {
        weights /= wsum;
        p = 0.0;
        n = 0.0;
        uint max_j = max(job.skin_count, 1u) - 1u;
        float4x4* mats = (float4x4*)pc_dskin.skins_bda;

        [unroll] for (uint i = 0u; i < 4u; ++i) {
            float w = weights[i];
            if (w <= 0.0) continue;
            uint j = min(joints[i], max_j);
            float4x4 bone = mats[job.skin_offset + j];
            float3 cur = mul(bone, float4(bind, 1.0)).xyz;
            p += w * cur;
            n += w * mul((float3x3)bone, normal);
            if (job.prev_skin_offset != job.skin_offset) {
                float4x4 prev_bone = mats[job.prev_skin_offset + j];
                delta += w * (mul(prev_bone, float4(bind, 1.0)).xyz - cur);
            }
        }
    }

    float strength = job.strength;
    if (strength < 1.0) {
        p = lerp(bind, p, strength);
        n = lerp(normal, n, strength);
    }

    int2 oct = int2(round(octEncode(dot(n, n) > 1e-12 ? normalize(n) : normal) * 32767.0));
    DeformedVertex dv;
    dv.pos = p;
    dv.oct_normal = (uint(oct.x) & 65535u) | (uint(oct.y) << 16u);
    dv.prev_delta = strength * delta;
    dv._pad0 = 0u;
    ((DeformedVertex*)pc_dskin.deformed_verts_bda)[task.vert_out_base + lv] = dv;
}

struct DeformPublishPush {
    uint64_t counters_bda;          // [2] = blas_build_count
    uint64_t tmp_blas_addrs_bda;
    uint64_t blas_slots_bda;
    uint64_t deform_blas_table_bda;
    uint max_poses;
    uint _pad0;
};
[[vk::push_constant]] ConstantBuffer<DeformPublishPush> pc_dpub;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_deform_publish(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    uint count = min(((uint*)pc_dpub.counters_bda)[2], pc_dpub.max_poses);
    if (i >= count) return;
    uint slot = ((uint*)pc_dpub.blas_slots_bda)[i];
    if (slot < pc_dpub.max_poses) {
        ((uint64_t*)pc_dpub.deform_blas_table_bda)[slot] = ((uint64_t*)pc_dpub.tmp_blas_addrs_bda)[i];
    }
}
