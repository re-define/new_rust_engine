// UE6-modeled Cluster Tessellation Rasterizer (`NaniteRasterizer.usf:563-660` + `NaniteDice.ush`).
//
// Processes each tessellated NDAG cluster in 32-thread batches (portable across Wave16/32/64):
// - Fast Path (`max(TessFactors) <= 8` & strictly in front of near plane):
//   Immediate Dice (`FDiceTask` + `DistributeWork` + 2×32 sliding vertex cache) writes
//   displaced micro-triangles directly into `VisBuffer64` with ZERO intermediate global queues!
// - Recursive Path (`max(TessFactors) > 8` or crossing near plane):
//   `FClusterSplitTask` splits coarse triangles into 16-byte `FSplitPatch`es in `SplitWorkQueue`
//   consumed by the 6-level recursive `tess_patch_split.slang` + `tess_patch_rasterize.slang`.
import common;
import ndag;
import skinning;
import tessellation;

struct ClusterTessPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t materials_bda;
    uint64_t skin_mats_bda;
    uint64_t vt_table_bda;
    uint64_t soft_tri_jobs_bda;
    uint64_t split_queue_bda;
    uint64_t vis64_bda;
    uint64_t cluster_args_bda;
    uint     count_word_idx;
    uint     pass_bit;
    uint     max_split_patches;
    uint     _pad0;
};

[[vk::push_constant]] ConstantBuffer<ClusterTessPush> pc;

// Cluster vertex cache (64 verts max per NDAG meshlet).
groupshared float3 sLocalPos[DAG_MAX_VERTICES];
groupshared float3 sLocalNrm[DAG_MAX_VERTICES];
groupshared float2 sUv[DAG_MAX_VERTICES];
groupshared float3 sViewPos[DAG_MAX_VERTICES];

// Portable 32-lane WorkDistribution & Immediate-Dice sliding vertex cache (works on Wave16/32/64!).
groupshared uint   sWorkAccum[32];
groupshared uint   sWorkSource[32];
groupshared uint   sWorkBoundary[32];
groupshared uint   sTaskVertData[32];  // packed (v0 | (v1<<8) | (v2<<16) | (tri<<24))
groupshared uint2  sTaskPatch[32];     // (table_offset, pattern_verts_tris)
groupshared uint4  sSplitEnc[32];      // initial encoded patch for FClusterSplitTask
groupshared float4 sPrevVert[32];      // (subpx_x, subpx_y, rev_z, clip_w)
groupshared float4 sCurrVert[32];

float edgeBiasTess(float2 e) {
    return (e.y < 0.0 || (e.y == 0.0 && e.x > 0.0)) ? 0.0 : (-1.0 / 65536.0);
}

void rasterizeMicroTri(
    uint64_t* vis64,
    uint scr_w,
    uint scr_h,
    float4 vt0,
    float4 vt1,
    float4 vt2,
    bool two_sided,
    bool flip_winding,
    uint hlod,
    uint vis_id
) {
    if (min(vt0.w, min(vt1.w, vt2.w)) <= 0.05 || min(vt0.z, min(vt1.z, vt2.z)) <= 0.0) {
        return;
    }
    float2 v0 = vt0.xy, v1 = vt1.xy, v2 = vt2.xy;
    float2 a = v1 - v0;
    float2 b = v2 - v0;
    float area = a.x * b.y - a.y * b.x;
    if (area == 0.0) return;
    if (!two_sided && (flip_winding ? (area < 0.0) : (area > 0.0))) return;

    int min_x = max(int(ceil(min(v0.x, min(v1.x, v2.x)) - 0.5)), 0);
    int max_x = min(int(floor(max(v0.x, max(v1.x, v2.x)) - 0.5)), int(scr_w) - 1);
    int min_y = max(int(ceil(min(v0.y, min(v1.y, v2.y)) - 0.5)), 0);
    int max_y = min(int(floor(max(v0.y, max(v1.y, v2.y)) - 0.5)), int(scr_h) - 1);
    if (min_x > max_x || min_y > max_y) return;

    float winding = (area > 0.0) ? 1.0 : -1.0;
    float2 e0 = (v2 - v1) * winding;
    float2 e1 = -b * winding;
    float2 e2 = a * winding;

    float2 origin = float2(float(min_x), float(min_y)) + 0.5;
    float2 r0 = origin - v0;
    float2 r1 = origin - v1;
    float2 r2 = origin - v2;

    float3 bias = float3(edgeBiasTess(e0), edgeBiasTess(e1), edgeBiasTess(e2));
    float3 row = float3(
        e0.x * r1.y - e0.y * r1.x,
        e1.x * r2.y - e1.y * r2.x,
        e2.x * r0.y - e2.y * r0.x
    ) + bias;
    float3 dx = -float3(e0.y, e1.y, e2.y);
    float3 dy =  float3(e0.x, e1.x, e2.x);
    float inv_area = rcp(abs(area));
    float2 dz = (float2(vt0.z, vt1.z) - vt2.z) * inv_area;
    int span_x = max_x - min_x;

    if (span_x > 4) {
        float3 inv_dx = float3(
            (dx.x != 0.0) ? rcp(dx.x) : 0.0,
            (dx.y != 0.0) ? rcp(dx.y) : 0.0,
            (dx.z != 0.0) ? rcp(dx.z) : 0.0
        );
        for (int py = min_y; py <= max_y; ++py) {
            int x_lo = 0;
            int x_hi = span_x;
            bool empty = false;
            [unroll]
            for (int j = 0; j < 3; ++j) {
                if (dx[j] > 0.0) {
                    x_lo = max(x_lo, int(ceil(-row[j] * inv_dx[j])) - 1);
                } else if (dx[j] < 0.0) {
                    x_hi = min(x_hi, int(floor(-row[j] * inv_dx[j])) + 1);
                } else if (row[j] < 0.0) {
                    empty = true;
                }
            }
            if (!empty && x_lo <= x_hi) {
                float3 c = row + dx * float(x_lo);
                uint offset = uint(py) * scr_w;
                for (int lx = x_lo; lx <= x_hi; ++lx) {
                    if (all(c >= 0.0)) {
                        float depth = vt2.z + fma(c.x, dz.x, c.y * dz.y);
                        int px = min_x + lx;
                        if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(px, py))) {
                            InterlockedMax(vis64[offset + uint(px)], packVis64(depth, vis_id));
                        }
                    }
                    c += dx;
                }
            }
            row += dy;
        }
    } else {
        for (int py = min_y; py <= max_y; ++py) {
            float3 c = row;
            uint offset = uint(py) * scr_w;
            for (int px = min_x; px <= max_x; ++px) {
                if (all(c >= 0.0)) {
                    float depth = vt2.z + fma(c.x, dz.x, c.y * dz.y);
                    if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(px, py))) {
                        InterlockedMax(vis64[offset + uint(px)], packVis64(depth, vis_id));
                    }
                }
                c += dx;
            }
            row += dy;
        }
    }
}

/// Portable 32-thread inclusive scan + compaction over `sWorkAccum` / `sWorkSource`.
/// Returns total work items across the 32 threads (`work_tail`) and number of active producers.
uint prepareDistribution32(uint lane, uint num_items, out uint out_active_producers) {
    sWorkAccum[lane] = num_items;
    sWorkBoundary[lane] = (num_items > 0u) ? 1u : 0u;
    GroupMemoryBarrierWithGroupSync();

    // Hillis-Steele inclusive prefix sum over 32 lanes in LDS (5 steps, wave-size agnostic!)
    [unroll]
    for (uint stride = 1u; stride < 32u; stride <<= 1u) {
        uint va = (lane >= stride) ? sWorkAccum[lane - stride] : 0u;
        uint vb = (lane >= stride) ? sWorkBoundary[lane - stride] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sWorkAccum[lane] += va;
        sWorkBoundary[lane] += vb;
        GroupMemoryBarrierWithGroupSync();
    }

    uint work_tail = sWorkAccum[31];
    out_active_producers = sWorkBoundary[31];
    uint my_accum = sWorkAccum[lane];
    uint compact_idx = sWorkBoundary[lane] - 1u;
    GroupMemoryBarrierWithGroupSync();

    // Compact active producers into dense prefix `[0 .. active_producers)`.
    sWorkSource[lane] = 0u;
    sWorkAccum[lane] = work_tail + 32u;
    GroupMemoryBarrierWithGroupSync();

    if (num_items > 0u) {
        sWorkSource[compact_idx] = lane;
        sWorkAccum[compact_idx] = my_accum;
    }
    GroupMemoryBarrierWithGroupSync();
    return work_tail;
}

/// Portable 32-thread exclusive prefix sum of binary `flag` in `sWorkBoundary`.
uint prefixSumBoundary32(uint lane, out uint out_total) {
    uint my_flag = sWorkBoundary[lane];
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint stride = 1u; stride < 32u; stride <<= 1u) {
        uint v = (lane >= stride) ? sWorkBoundary[lane - stride] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sWorkBoundary[lane] += v;
        GroupMemoryBarrierWithGroupSync();
    }
    out_total = sWorkBoundary[31];
    return sWorkBoundary[lane] - my_flag;
}

[shader("compute")]
[numthreads(32, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid3 : SV_GroupThreadID) {
    uint lane = gtid3.x;
    uint half_limit = DAG_TRI_LIMIT >> 1u;
    uint slot_rev = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint* args = (uint*)pc.cluster_args_bda;
    uint total = min(args[pc.count_word_idx], half_limit);
    if (slot_rev >= total) return;

    uint cluster_slot = DAG_TRI_LIMIT - 1u - slot_rev;
    uint4 job = unpackTriangleJob(((uint2*)pc.soft_tri_jobs_bda)[cluster_slot]);
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    uint64_t page_bda;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;
    fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);
    uint vcnt = min(m.vertex_count, DAG_MAX_VERTICES);
    uint tcnt = min(m.triangle_count, DAG_MAX_TRIANGLES);

    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 scr_sz = float2(scr_w, scr_h);

    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, job.w, eff_mesh, eff_mat_idx, model, lod_model);
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[eff_mat_idx];
    float4x4 mvp = mul(cam.view_proj, model);
    float4x4 mv = mul(cam.view, model);
    float inst_scale = extentScale(model);
    float low_tess_dist = calcDisplacementLowTessDistance(cam, mat, inst_scale);
    float inv_dice_rate = asfloat(mat.tess_extra.z);
    float near_z = max(cam.cull_limits.w, 0.05);

    bool two_sided = (eff_mesh.mesh_flags & MESH_FLAG_BACKFACE_CULLABLE) == 0u
        || (mat.extra_slots.w & MAT_FLAG_DOUBLE_SIDED) != 0u;
    bool flip_winding = determinant((float3x3)model) < 0.0;
    uint hlod = hlodMask(inst);

    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));

    // Phase A: Load & skin all cluster vertices (`<= 64`) into LDS.
    for (uint i = lane; i < vcnt; i += 32u) {
        uint pvi = m.vertex_offset + i;
        VertexData v = page_verts[pvi];
        float3 lp = v.pos;
        float3 ln = unpackVertexNormal(v.oct_normal);
        uint4 j;
        float4 w;
        if (loadSkinWeights(inst, pc.skin_mats_bda, skin_bda, pvi, j, w)) {
            float4x4 sm = blendedSkinMatrix(pc.skin_mats_bda, inst.skin_offset, j, w);
            lp = mul(sm, float4(v.pos, 1.0)).xyz;
            ln = normalize(mul((float3x3)sm, ln));
        }
        float3 pv = mul(mv, float4(lp, 1.0)).xyz;
        sLocalPos[i] = lp;
        sLocalNrm[i] = ln;
        sUv[i] = v.uv;
        // Convert RH view Z to positive forward depth matching UE6 `GetTessFactors`.
        sViewPos[i] = float3(pv.x, pv.y, -pv.z);
    }
    GroupMemoryBarrierWithGroupSync();

    uint* m_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    uint4* split_queue = (uint4*)pc.split_queue_bda;
    uint state_word = CARGS_TESS_QUEUE_STATE + (pc.pass_bit == 0u ? 0u : 2u);

    // Phase B: Process cluster triangles in 32-lane batches (Immediate Dice + Cluster Split).
    for (uint t_base = 0u; t_base < tcnt; t_base += 32u) {
        uint t = t_base + lane;
        bool valid = t < tcnt;
        uint3 vi = uint3(0u, 0u, 0u);
        float3 pv[3];
        pv[0] = float3(0, 0, 1);
        pv[1] = float3(0, 0, 1);
        pv[2] = float3(0, 0, 1);

        if (valid) {
            uint packed = m_tris[m.triangle_offset + t];
            vi = uint3(packed & 0xFFu, (packed >> 8u) & 0xFFu, (packed >> 16u) & 0xFFu);
            pv[0] = sViewPos[vi.x];
            pv[1] = sViewPos[vi.y];
            pv[2] = sViewPos[vi.z];
            // Reject triangles completely behind the near plane.
            if (max(pv[0].z, max(pv[1].z, pv[2].z)) <= near_z * 0.25) {
                valid = false;
            }
        }

        bool all_in_front = valid && (min(pv[0].z, min(pv[1].z, pv[2].z)) > near_z);
        float3 tess_factors = valid ? getTessFactors(cam, pv, low_tess_dist, inv_dice_rate) : float3(0.0);
        float max_tf = max(tess_factors.x, max(tess_factors.y, tess_factors.z));

        bool can_dice = valid && all_in_front && (max_tf <= float(TESS_TABLE_IMMEDIATE_SIZE));
        bool needs_split = valid && !can_dice;

        // ---------------------------------------------------------------------
        // Fast Path: UE6 Immediate Dice (`max(TessFactors) <= 8`)
        // ---------------------------------------------------------------------
        uint dice_num_tris = 0u;
        if (can_dice) {
            uint3 vd = vi;
            TessellatedPatch tp;
            tp.init(cam, tess_factors, vd, true);
            dice_num_tris = tp.getNumTris();
            sTaskVertData[lane] = (vd.x & 0xFFu)
                | ((vd.y & 0xFFu) << 8u)
                | ((vd.z & 0xFFu) << 16u)
                | ((t & 0xFFu) << 24u);
            sTaskPatch[lane] = uint2(tp.table_offset, tp.pattern_verts_tris);
        }

        uint dice_producers = 0u;
        uint dice_tail = prepareDistribution32(lane, dice_num_tris, dice_producers);
        if (dice_tail > 0u) {
            if (lane == 0u) {
                InterlockedAdd(args[CARGS_STAT_TESS_IMMEDIATE_TRIS], dice_tail);
            }
            sPrevVert[lane] = float4(0.0);
            GroupMemoryBarrierWithGroupSync();

            uint src_head = 0u;
            for (uint work_head = 0u; work_head < dice_tail; work_head += 32u) {
                sWorkBoundary[lane] = 0u;
                GroupMemoryBarrierWithGroupSync();

                if (lane < dice_producers) {
                    uint acc = sWorkAccum[lane];
                    if (acc > work_head) {
                        uint last_item = acc - work_head - 1u;
                        if (last_item < 32u) {
                            sWorkBoundary[last_item] = 1u;
                        }
                    }
                }
                GroupMemoryBarrierWithGroupSync();

                uint boundary_count = 0u;
                uint prefix = prefixSumBoundary32(lane, boundary_count);

                bool active = (work_head + lane) < dice_tail;
                uint q_idx = active ? min(src_head + prefix, dice_producers - 1u) : 0u;
                uint src_lane = sWorkSource[q_idx];
                uint first_item = (q_idx > 0u) ? sWorkAccum[q_idx - 1u] : 0u;
                uint local_item = active ? (work_head + lane - first_item) : 0u;

                uint pdata = sTaskVertData[src_lane];
                uint v_i0 = pdata & 0xFFu;
                uint v_i1 = (pdata >> 8u) & 0xFFu;
                uint v_i2 = (pdata >> 16u) & 0xFFu;
                uint base_tri = (pdata >> 24u) & 0xFFu;

                TessellatedPatch tp;
                uint2 raw_tp = sTaskPatch[src_lane];
                tp.table_offset = raw_tp.x;
                tp.pattern_verts_tris = raw_tp.y;

                // Evaluate 1 new vertex per lane (`local_item`) using UE6 immediate-table cache invariant!
                float4 my_vert = float4(0.0, 0.0, -1.0, -1.0);
                if (active) {
                    float3 bary = tp.getVert(cam, local_item);
                    float4 clip = evaluateTessDomain(
                        cam, pc.vt_table_bda, mat, model, mvp,
                        inst_scale, low_tess_dist, inv_dice_rate,
                        sLocalPos[v_i0], sLocalPos[v_i1], sLocalPos[v_i2],
                        sLocalNrm[v_i0], sLocalNrm[v_i1], sLocalNrm[v_i2],
                        sUv[v_i0], sUv[v_i1], sUv[v_i2],
                        bary
                    );
                    if (clip.w > 0.05) {
                        float inv_w = rcp(clip.w);
                        float2 px = (clip.xy * (0.5 * inv_w) + 0.5) * scr_sz;
                        float2 subpx = round(px * 256.0) * (1.0 / 256.0);
                        my_vert = float4(subpx, clip.z * inv_w, clip.w);
                    }
                }
                sCurrVert[lane] = my_vert;
                GroupMemoryBarrierWithGroupSync();

                if (active) {
                    uint3 tri_vi = tp.getIndexes(cam, local_item);
                    // Leading vertex-priming degenerates have `tri_vi.x == tri_vi.y == tri_vi.z`.
                    if (tri_vi.x != tri_vi.y && tri_vi.y != tri_vi.z && tri_vi.z != tri_vi.x) {
                        int rel_y = int(lane) - int(local_item - tri_vi.y);
                        int rel_z = int(lane) - int(local_item - tri_vi.z);
                        float4 vt0 = sCurrVert[lane];
                        float4 vt1 = (rel_y >= 0) ? sCurrVert[uint(rel_y)] : sPrevVert[uint(rel_y + 32)];
                        float4 vt2 = (rel_z >= 0) ? sCurrVert[uint(rel_z)] : sPrevVert[uint(rel_z + 32)];
                        // Note: if `tp` flipped winding (`0x1000`), `tp.getIndexes` swapped `y` and `z`,
                        // so `vi.x` is always the newest vertex (`local_item`) and `(vt0, vt1, vt2)` has exact winding!
                        uint vis_id = packVisDagTri(pc.pass_bit, cluster_slot | VIS_DAG_SOFT_BIT, base_tri);
                        rasterizeMicroTri(vis64, scr_w, scr_h, vt0, vt1, vt2, two_sided, flip_winding, hlod, vis_id);
                    }
                }
                GroupMemoryBarrierWithGroupSync();
                sPrevVert[lane] = sCurrVert[lane];
                GroupMemoryBarrierWithGroupSync();
                src_head += boundary_count;
            }
        }

        // ---------------------------------------------------------------------
        // Recursive Path: UE6 `FClusterSplitTask` -> emit 16 B `FSplitPatch` into `SplitWorkQueue`
        // ---------------------------------------------------------------------
        uint split_num_tris = 0u;
        if (needs_split) {
            uint4 enc;
            enc.x = packPatchHeader(pc.pass_bit, cluster_slot, t);
            enc.y = TESS_BARYCENTRIC_MAX;
            enc.z = TESS_BARYCENTRIC_MAX << 16u;
            enc.w = 0u;

            float3 split_tf = clamp(
                getSplitFactors(tess_factors),
                float3(1.0),
                float3(float(TESS_TABLE_IMMEDIATE_SIZE))
            );
            TessellatedPatch tp;
            uint3 enc_bary = enc.yzw;
            tp.init(cam, split_tf, enc_bary, false);
            enc.yzw = enc_bary;
            split_num_tris = tp.getNumTris();
            sSplitEnc[lane] = enc;
            sTaskPatch[lane] = uint2(tp.table_offset, tp.pattern_verts_tris);
        }

        uint split_producers = 0u;
        uint split_tail = prepareDistribution32(lane, split_num_tris, split_producers);
        if (split_tail > 0u) {
            uint src_head = 0u;
            for (uint work_head = 0u; work_head < split_tail; work_head += 32u) {
                sWorkBoundary[lane] = 0u;
                GroupMemoryBarrierWithGroupSync();

                if (lane < split_producers) {
                    uint acc = sWorkAccum[lane];
                    if (acc > work_head) {
                        uint last_item = acc - work_head - 1u;
                        if (last_item < 32u) {
                            sWorkBoundary[last_item] = 1u;
                        }
                    }
                }
                GroupMemoryBarrierWithGroupSync();

                uint boundary_count = 0u;
                uint prefix = prefixSumBoundary32(lane, boundary_count);

                bool active = (work_head + lane) < split_tail;
                if (active) {
                    uint q_idx = min(src_head + prefix, split_producers - 1u);
                    uint src_lane = sWorkSource[q_idx];
                    uint first_item = (q_idx > 0u) ? sWorkAccum[q_idx - 1u] : 0u;
                    uint local_item = work_head + lane - first_item;

                    uint4 parent_enc = sSplitEnc[src_lane];
                    SplitPatch sp;
                    sp.decode(parent_enc);

                    TessellatedPatch tp;
                    uint2 raw_tp = sTaskPatch[src_lane];
                    tp.table_offset = raw_tp.x;
                    tp.pattern_verts_tris = raw_tp.y;

                    uint3 sub_vi = tp.getIndexes(cam, local_item);
                    uint4 child_enc;
                    child_enc.x = parent_enc.x;
                    child_enc.y = encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.x)));
                    child_enc.z = encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.y)));
                    child_enc.w = encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.z)));

                    if (child_enc.y != child_enc.z
                        && child_enc.z != child_enc.w
                        && child_enc.w != child_enc.y)
                    {
                        uint write_off = 0u;
                        InterlockedAdd(args[state_word], 1u, write_off);
                        if (write_off < pc.max_split_patches) {
                            split_queue[write_off] = child_enc;
                        } else {
                            InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 3u], 1u);
                            InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], 1u);
                        }
                    }
                }
                GroupMemoryBarrierWithGroupSync();
                src_head += boundary_count;
            }
        }
    }
}
