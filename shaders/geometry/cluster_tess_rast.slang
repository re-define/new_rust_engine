// UE6-modeled Cluster Tessellation Rasterizer (`NaniteRasterizer.usf:563-660` + `NaniteDice.ush`).
//
// Processes each tessellated NDAG cluster with 4 concurrent Wave32 warps (`[numthreads(128,1,1)]`):
// - Phase A: Loads & skins all `<= 128` vertices in one pass + hoists WG-uniform `TessDomainState`
//   (RVT height volume + VT descriptor + uniform `WaveReadLaneFirst` texture slots) & 5 local frustum planes.
// - Fast Path (`max(TessFactors) <= 8` & strictly in front of near plane):
//   Zero-barrier Wave32 register-only `FDiceTask` + `WaveReadLaneAt` sliding vertex cache writes
//   displaced micro-triangles directly into `VisBuffer64` (portable LDS fallback for non-Wave32).
// - Recursive Path (`max(TessFactors) > 8` or crossing near plane):
//   `FClusterSplitTask` emits 16-byte `FSplitPatch`es via direct 15-bit integer barycentric
//   permutation and single wave-level queue reservation into `SplitWorkQueue`.
import core.common;
import geometry.ndag;
import core.skinning;
import geometry.tessellation;
#include "geometry/soft_rast_24_8.slang"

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

// 16 B-aligned packed cluster vertex cache (`<= 128` verts): `xyz = pos/nrm`, `w = uv.x/y`.
groupshared float4 sPosU[DAG_MAX_VERTICES];
groupshared float4 sNrmV[DAG_MAX_VERTICES];
groupshared float3 sViewPos[DAG_MAX_VERTICES];

// Portable fallback LDS used ONLY on non-Wave32 devices (`WaveGetLaneCount() != 32u`).
groupshared uint   sWorkAccum[32];
groupshared uint   sWorkSource[32];
groupshared uint   sWorkBoundary[32];
groupshared uint   sTaskVertData[32];
groupshared uint2  sTaskPatch[32];
groupshared float3 sPrevVert[32];
groupshared float3 sCurrVert[32];
groupshared uint   sSplitMeta[32];

uint findNthSetBit32(uint mask, uint n) {
    uint pos = 0u;
    uint c = countbits(mask & 0x0000FFFFu);
    if (n >= c) { n -= c; pos += 16u; mask >>= 16u; }
    c = countbits(mask & 0x000000FFu);
    if (n >= c) { n -= c; pos += 8u; mask >>= 8u; }
    c = countbits(mask & 0x0000000Fu);
    if (n >= c) { n -= c; pos += 4u; mask >>= 4u; }
    c = countbits(mask & 0x00000003u);
    if (n >= c) { n -= c; pos += 2u; mask >>= 2u; }
    c = mask & 1u;
    if (n >= c) { pos += 1u; }
    return pos;
}

uint encodePermutedVert(GpuCamera cam, uint idx, uint p0, uint p1, uint p2) {
    uint raw = ((uint*)cam.tess_verts_indices_bda)[idx];
    uint bx = raw & 0xFFFFu;
    uint by = raw >> 16u;
    uint bz = TESS_BARYCENTRIC_MAX - bx - by;
    uint ox = (p0 == 0u) ? bx : ((p1 == 0u) ? by : bz);
    uint oy = (p0 == 1u) ? bx : ((p1 == 1u) ? by : bz);
    return ox | (oy << 16u);
}

bool triInLocalFrustum(float4 planes[5], float3 lp0, float3 lp1, float3 lp2, float r_world) {
    [unroll]
    for (uint i = 0u; i < 5u; ++i) {
        float4 p = planes[i];
        float d0 = dot(p.xyz, lp0) + p.w;
        float d1 = dot(p.xyz, lp1) + p.w;
        float d2 = dot(p.xyz, lp2) + p.w;
        if (max(d0, max(d1, d2)) < -r_world) return false;
    }
    return true;
}

uint reserveSplitBatchWave(uint* args, uint state_word, uint split_tail) {
    uint batch_base = 0u;
    if (WaveIsFirstLane()) {
        InterlockedAdd(args[state_word], split_tail, batch_base);
        uint accepted = min(split_tail, pc.max_split_patches - min(batch_base, pc.max_split_patches));
        if (accepted < split_tail) {
            uint ovf = split_tail - accepted;
            InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 3u], ovf);
            InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], ovf);
        }
    }
    return WaveReadLaneFirst(batch_base);
}

// 128-thread-safe portable LDS distribution helper (invoked uniformly by all 128 lanes when Wave != 32).
uint prepareDistFallback(uint gtid, uint num_items, out uint out_producers) {
    if (gtid < 32u) {
        sWorkAccum[gtid] = num_items;
        sWorkBoundary[gtid] = (num_items > 0u) ? 1u : 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint stride = 1u; stride < 32u; stride <<= 1u) {
        uint va = (gtid < 32u && gtid >= stride) ? sWorkAccum[gtid - stride] : 0u;
        uint vb = (gtid < 32u && gtid >= stride) ? sWorkBoundary[gtid - stride] : 0u;
        GroupMemoryBarrierWithGroupSync();
        if (gtid < 32u) {
            sWorkAccum[gtid] += va;
            sWorkBoundary[gtid] += vb;
        }
        GroupMemoryBarrierWithGroupSync();
    }
    uint work_tail = sWorkAccum[31];
    out_producers = sWorkBoundary[31];
    uint my_accum = (gtid < 32u) ? sWorkAccum[gtid] : 0u;
    uint compact_idx = (gtid < 32u && sWorkBoundary[gtid] > 0u) ? (sWorkBoundary[gtid] - 1u) : 0u;
    GroupMemoryBarrierWithGroupSync();
    if (gtid < 32u) {
        sWorkSource[gtid] = 0u;
        sWorkAccum[gtid] = work_tail + 32u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (gtid < 32u && num_items > 0u) {
        sWorkSource[compact_idx] = gtid;
        sWorkAccum[compact_idx] = my_accum;
    }
    GroupMemoryBarrierWithGroupSync();
    return work_tail;
}

bool beginSliceFallback(
    uint gtid,
    uint work_head,
    uint work_tail,
    uint producers,
    uint src_head,
    out uint out_src_lane,
    out uint out_local_item,
    out uint out_boundary_count
) {
    if (gtid < 32u) sWorkBoundary[gtid] = 0u;
    GroupMemoryBarrierWithGroupSync();
    if (gtid < producers) {
        uint acc = sWorkAccum[gtid];
        if (acc > work_head) {
            uint last_item = acc - work_head - 1u;
            if (last_item < 32u) sWorkBoundary[last_item] = 1u;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint my_flag = (gtid < 32u) ? sWorkBoundary[gtid] : 0u;
    [unroll]
    for (uint stride = 1u; stride < 32u; stride <<= 1u) {
        uint v = (gtid < 32u && gtid >= stride) ? sWorkBoundary[gtid - stride] : 0u;
        GroupMemoryBarrierWithGroupSync();
        if (gtid < 32u) sWorkBoundary[gtid] += v;
        GroupMemoryBarrierWithGroupSync();
    }
    out_boundary_count = sWorkBoundary[31];
    uint prefix = (gtid < 32u) ? (sWorkBoundary[gtid] - my_flag) : 0u;
    bool active = (gtid < 32u) && ((work_head + gtid) < work_tail);
    uint q_idx = active ? min(src_head + prefix, producers - 1u) : 0u;
    out_src_lane = sWorkSource[q_idx];
    uint first_item = (q_idx > 0u) ? sWorkAccum[q_idx - 1u] : 0u;
    out_local_item = active ? (work_head + gtid - first_item) : 0u;
    return active;
}

[shader("compute")]
[numthreads(128, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid3 : SV_GroupThreadID) {
    uint gtid = gtid3.x;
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
    uint vcnt = min(meshletVertexCount(m), DAG_MAX_VERTICES);
    uint tcnt = min(meshletTriangleCount(m), DAG_MAX_TRIANGLES);
    uint m_voff = meshletVertexOffset(m);
    uint m_toff = meshletTriangleOffset(m);

    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 scr_sz = float2(scr_w, scr_h);

    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, job.w, eff_mesh, eff_mat_idx, model, lod_model);
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[eff_mat_idx];
    float4x4 mvp = preciseMul4x4(cam.view_proj, model);
    float4x4 mv = preciseMul4x4(cam.view, model);
    float inst_scale = extentScale(model);
    float low_tess_dist = calcDisplacementLowTessDistance(cam, mat, inst_scale);
    float inv_dice_rate = asfloat(mat.tess_extra.z);
    float near_z = max(cam.cull_limits.w, 0.05);

    TessDomainState domain = initTessDomainState(
        cam, pc.vt_table_bda, mat, inst_scale, low_tess_dist, inv_dice_rate
    );

    bool two_sided = (eff_mesh.mesh_flags & MESH_FLAG_BACKFACE_CULLABLE) == 0u
        || (mat.extra_slots.w & MAT_FLAG_DOUBLE_SIDED) != 0u;
    bool flip_winding = determinant((float3x3)model) < 0.0;
    uint hlod = hlodMask(inst);

    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));

    // Phase A: Load & skin all `<= 128` cluster vertices in a single pass into 16 B-aligned LDS.
    if (gtid < vcnt) {
        uint pvi = m_voff + gtid;
        VertexData v = page_verts[pvi];
        float3 lp = v.pos;
        float3 ln = unpackVertexNormal(v.oct_normal);
        skinPositionNormal(inst, pc.skin_mats_bda, skin_bda, pvi, lp, ln);
        float3 pv = preciseMul4(mv, float4(lp, 1.0)).xyz;
        sPosU[gtid] = float4(lp, v.uv.x);
        sNrmV[gtid] = float4(ln, v.uv.y);
        // Convert RH view Z to positive forward depth matching UE6 `GetTessFactors`.
        sViewPos[gtid] = float3(pv.x, pv.y, -pv.z);
    }
    GroupMemoryBarrierWithGroupSync();

    // Hoist object-local 5-plane frustum and base world displacement bound once per workgroup.
    float4x4 model_t = transpose(model);
    float4 local_planes[5];
    [unroll]
    for (uint pi = 0u; pi < 5u; ++pi) {
        local_planes[pi] = mul(model_t, cam.frustum_planes[pi]);
    }
    float base_disp_world = 0.01;
    if (domain.rvt_active != 0u) {
        base_disp_world += max(mat.displacement.x, 0.35);
    }
    if (domain.disp_mode != 0u) {
        base_disp_world += max(domain.disp_center, 1.0 - domain.disp_center) * domain.disp_mag * inst_scale;
    }

    uint* m_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    uint4* split_queue = (uint4*)pc.split_queue_bda;
    uint state_word = CARGS_TESS_QUEUE_STATE + (pc.pass_bit == 0u ? 0u : 2u);
    bool need_uv = domain.disp_mode >= 3u;

    // =========================================================================
    // Phase B (Fast Wave32 Path): 4 independent 32-triangle waves in parallel,
    // ZERO inner barriers, ZERO work/vertex-cache LDS!
    // =========================================================================
    if (WaveGetLaneCount() == 32u) {
        uint lane = gtid & 31u;
        uint t = gtid;
        bool valid = t < tcnt;
        uint3 vi = uint3(0u, 0u, 0u);
        float3 pv[3];
        pv[0] = float3(0, 0, 1);
        pv[1] = float3(0, 0, 1);
        pv[2] = float3(0, 0, 1);

        if (valid) {
            uint packed = m_tris[m_toff + t];
            vi = uint3(packed & 0xFFu, (packed >> 8u) & 0xFFu, (packed >> 16u) & 0xFFu);
            pv[0] = sViewPos[vi.x];
            pv[1] = sViewPos[vi.y];
            pv[2] = sViewPos[vi.z];
            if (max(pv[0].z, max(pv[1].z, pv[2].z)) <= near_z * 0.25) {
                valid = false;
            } else {
                float3 lp0 = sPosU[vi.x].xyz;
                float3 lp1 = sPosU[vi.y].xyz;
                float3 lp2 = sPosU[vi.z].xyz;
                float r_world = base_disp_world;
                if (domain.has_pn != 0u) {
                    float max_edge = max(
                        length(lp1 - lp0),
                        max(length(lp2 - lp1), length(lp0 - lp2))
                    );
                    r_world += 0.67 * max_edge * inst_scale * domain.pn_strength;
                }
                if (!triInLocalFrustum(local_planes, lp0, lp1, lp2, r_world)) {
                    valid = false;
                }
            }
        }

        if (!WaveActiveAnyTrue(valid)) return;

        bool all_in_front = valid && (min(pv[0].z, min(pv[1].z, pv[2].z)) > near_z);
        float3 tess_factors = valid ? getTessFactors(cam, pv, low_tess_dist, inv_dice_rate) : float3(0.0);
        float max_tf = max(tess_factors.x, max(tess_factors.y, tess_factors.z));

        bool can_dice = valid && all_in_front && (max_tf <= float(TESS_TABLE_IMMEDIATE_SIZE));
        bool needs_split = valid && !can_dice;

        // ---------------------------------------------------------------------
        // Fast Path: Register-Only Wave32 Immediate Dice (`max(TessFactors) <= 8`)
        // ---------------------------------------------------------------------
        uint dice_num_tris = 0u;
        uint my_task_vd = 0u;
        uint2 my_task_tp = uint2(0u, 0u);
        if (can_dice) {
            uint3 vd = vi;
            TessellatedPatch tp;
            tp.init(cam, tess_factors, vd, true);
            dice_num_tris = tp.getNumTris();
            my_task_vd = (vd.x & 0xFFu)
                | ((vd.y & 0xFFu) << 8u)
                | ((vd.z & 0xFFu) << 16u)
                | ((t & 0xFFu) << 24u);
            my_task_tp = uint2(tp.table_offset, tp.pattern_verts_tris);
        }

        uint dice_tail = WaveActiveSum(dice_num_tris);
        if (dice_tail > 0u) {
            if (lane == 0u) {
                InterlockedAdd(args[CARGS_STAT_TESS_IMMEDIATE_TRIS], dice_tail);
            }
            uint my_accum = WavePrefixSum(dice_num_tris) + dice_num_tris;
            uint has_mask = WaveActiveBallot(dice_num_tris > 0u).x;
            uint producers = countbits(has_mask);
            uint work_source = (lane < producers) ? findNthSetBit32(has_mask, lane) : 0u;
            uint work_accum = WaveReadLaneAt(my_accum, work_source);
            if (lane >= producers) work_accum = dice_tail + 32u;

            float3 prev_vert = float3(0.0, 0.0, -1.0);
            uint src_head = 0u;
            for (uint work_head = 0u; work_head < dice_tail; work_head += 32u) {
                uint bbit = 0u;
                if (lane < producers && work_accum > work_head) {
                    uint last_item = work_accum - work_head - 1u;
                    if (last_item < 32u) bbit = 1u << last_item;
                }
                uint bmask = WaveActiveBitOr(bbit);
                uint boundary_count = countbits(bmask);
                uint prefix = countbits(bmask & ((1u << lane) - 1u));
                bool active = (work_head + lane) < dice_tail;
                uint q_idx = active ? min(src_head + prefix, producers - 1u) : 0u;
                uint src_lane = WaveReadLaneAt(work_source, q_idx);
                uint prev_q = (q_idx > 0u) ? (q_idx - 1u) : 0u;
                uint prev_acc = WaveReadLaneAt(work_accum, prev_q);
                uint first_item = (q_idx > 0u) ? prev_acc : 0u;
                uint local_item = active ? (work_head + lane - first_item) : 0u;

                uint pdata = WaveReadLaneAt(my_task_vd, src_lane);
                uint2 raw_tp = WaveReadLaneAt(my_task_tp, src_lane);
                uint v_i0 = pdata & 0xFFu;
                uint v_i1 = (pdata >> 8u) & 0xFFu;
                uint v_i2 = (pdata >> 16u) & 0xFFu;
                uint base_tri = (pdata >> 24u) & 0xFFu;

                TessellatedPatch tp;
                tp.table_offset = raw_tp.x;
                tp.pattern_verts_tris = raw_tp.y;

                float3 my_vert = float3(0.0, 0.0, -1.0);
                if (active) {
                    float3 bary = tp.getVert(cam, local_item);
                    float4 p0u = sPosU[v_i0], p1u = sPosU[v_i1], p2u = sPosU[v_i2];
                    float4 n0v = sNrmV[v_i0], n1v = sNrmV[v_i1], n2v = sNrmV[v_i2];
                    float2 uv0 = need_uv ? float2(p0u.w, n0v.w) : float2(0.0);
                    float2 uv1 = need_uv ? float2(p1u.w, n1v.w) : float2(0.0);
                    float2 uv2 = need_uv ? float2(p2u.w, n2v.w) : float2(0.0);
                    float4 clip = evaluateTessDomainState(
                        domain, model, mvp,
                        p0u.xyz, p1u.xyz, p2u.xyz,
                        n0v.xyz, n1v.xyz, n2v.xyz,
                        uv0, uv1, uv2,
                        bary
                    );
                    if (clip.w > 0.05) {
                        float inv_w = rcp(clip.w);
                        float2 px = (clip.xy * (0.5 * inv_w) + 0.5) * scr_sz;
                        float2 subpx = round(px * 256.0) * (1.0 / 256.0);
                        my_vert = float3(subpx, clip.z * inv_w);
                    }
                }

                bool emit_tri = false;
                int rel_y = 0, rel_z = 0;
                if (active) {
                    uint3 tri_vi = tp.getIndexes(cam, local_item);
                    if (tri_vi.x != tri_vi.y && tri_vi.y != tri_vi.z && tri_vi.z != tri_vi.x) {
                        rel_y = int(lane) - int(local_item - tri_vi.y);
                        rel_z = int(lane) - int(local_item - tri_vi.z);
                        emit_tri = true;
                    }
                }
                uint ly = uint(rel_y) & 31u;
                uint lz = uint(rel_z) & 31u;
                float3 curr_y = WaveReadLaneAt(my_vert, ly);
                float3 prev_y = WaveReadLaneAt(prev_vert, ly);
                float3 curr_z = WaveReadLaneAt(my_vert, lz);
                float3 prev_z = WaveReadLaneAt(prev_vert, lz);
                if (emit_tri) {
                    float3 vt0 = my_vert;
                    float3 vt1 = (rel_y >= 0) ? curr_y : prev_y;
                    float3 vt2 = (rel_z >= 0) ? curr_z : prev_z;
                    if (min(vt0.z, min(vt1.z, vt2.z)) > 0.0) {
                        uint vis_id = packVisDagTri(pc.pass_bit, cluster_slot | VIS_DAG_SOFT_BIT, base_tri);
                        rasterizeTri24_8_fast(
                            vis64, scr_w, scr_h,
                            vt0.xy, vt1.xy, vt2.xy,
                            vt0.z, vt1.z, vt2.z,
                            two_sided, flip_winding, hlod, vis_id
                        );
                    }
                }
                prev_vert = my_vert;
                src_head += boundary_count;
            }
        }

        // ---------------------------------------------------------------------
        // Recursive Path: Direct 15-Bit Integer Barycentric Permutation + Single Atomic
        // ---------------------------------------------------------------------
        uint split_num_tris = 0u;
        uint my_split_meta = 0u;
        uint2 my_split_tp = uint2(0u, 0u);
        if (needs_split) {
            float3 split_tf = clamp(
                getSplitFactors(tess_factors),
                float3(1.0),
                float3(float(TESS_TABLE_IMMEDIATE_SIZE))
            );
            TessellatedPatch tp;
            uint3 perm = uint3(0u, 1u, 2u);
            tp.init(cam, split_tf, perm, false);
            split_num_tris = tp.getNumTris();
            my_split_meta = (t & 0x7Fu) | (perm.x << 8u) | (perm.y << 10u) | (perm.z << 12u);
            my_split_tp = uint2(tp.table_offset, tp.pattern_verts_tris);
        }

        uint split_tail = WaveActiveSum(split_num_tris);
        if (split_tail > 0u) {
            uint batch_base = reserveSplitBatchWave(args, state_word, split_tail);
            uint my_accum = WavePrefixSum(split_num_tris) + split_num_tris;
            uint has_mask = WaveActiveBallot(split_num_tris > 0u).x;
            uint producers = countbits(has_mask);
            uint work_source = (lane < producers) ? findNthSetBit32(has_mask, lane) : 0u;
            uint work_accum = WaveReadLaneAt(my_accum, work_source);
            if (lane >= producers) work_accum = split_tail + 32u;

            uint src_head = 0u;
            for (uint work_head = 0u; work_head < split_tail; work_head += 32u) {
                uint bbit = 0u;
                if (lane < producers && work_accum > work_head) {
                    uint last_item = work_accum - work_head - 1u;
                    if (last_item < 32u) bbit = 1u << last_item;
                }
                uint bmask = WaveActiveBitOr(bbit);
                uint boundary_count = countbits(bmask);
                uint prefix = countbits(bmask & ((1u << lane) - 1u));
                bool active = (work_head + lane) < split_tail;
                uint q_idx = active ? min(src_head + prefix, producers - 1u) : 0u;
                uint src_lane = WaveReadLaneAt(work_source, q_idx);
                uint prev_q = (q_idx > 0u) ? (q_idx - 1u) : 0u;
                uint prev_acc = WaveReadLaneAt(work_accum, prev_q);
                uint first_item = (q_idx > 0u) ? prev_acc : 0u;
                uint local_item = active ? (work_head + lane - first_item) : 0u;

                uint smeta = WaveReadLaneAt(my_split_meta, src_lane);
                uint2 raw_tp = WaveReadLaneAt(my_split_tp, src_lane);
                if (active) {
                    uint write_off = batch_base + work_head + lane;
                    if (write_off < pc.max_split_patches) {
                        uint base_t = smeta & 0x7Fu;
                        uint p0 = (smeta >> 8u) & 3u;
                        uint p1 = (smeta >> 10u) & 3u;
                        uint p2 = (smeta >> 12u) & 3u;
                        TessellatedPatch tp;
                        tp.table_offset = raw_tp.x;
                        tp.pattern_verts_tris = raw_tp.y;
                        uint3 sub_vi = tp.getIndexes(cam, local_item);
                        uint4 child_enc = uint4(
                            packPatchHeader(pc.pass_bit, cluster_slot, base_t),
                            encodePermutedVert(cam, tp.table_offset + sub_vi.x, p0, p1, p2),
                            encodePermutedVert(cam, tp.table_offset + sub_vi.y, p0, p1, p2),
                            encodePermutedVert(cam, tp.table_offset + sub_vi.z, p0, p1, p2)
                        );
                        split_queue[write_off] = child_enc;
                    }
                }
                src_head += boundary_count;
            }
        }
        return;
    }

    // =========================================================================
    // Portable Fallback Path (WaveGetLaneCount() != 32u): 32-lane LDS batches
    // =========================================================================
    for (uint t_base = 0u; t_base < tcnt; t_base += 32u) {
        uint t = t_base + gtid;
        bool valid = (gtid < 32u) && (t < tcnt);
        uint3 vi = uint3(0u, 0u, 0u);
        float3 pv[3];
        pv[0] = float3(0, 0, 1);
        pv[1] = float3(0, 0, 1);
        pv[2] = float3(0, 0, 1);

        if (valid) {
            uint packed = m_tris[m_toff + t];
            vi = uint3(packed & 0xFFu, (packed >> 8u) & 0xFFu, (packed >> 16u) & 0xFFu);
            pv[0] = sViewPos[vi.x];
            pv[1] = sViewPos[vi.y];
            pv[2] = sViewPos[vi.z];
            if (max(pv[0].z, max(pv[1].z, pv[2].z)) <= near_z * 0.25) {
                valid = false;
            } else {
                float3 lp0 = sPosU[vi.x].xyz;
                float3 lp1 = sPosU[vi.y].xyz;
                float3 lp2 = sPosU[vi.z].xyz;
                float r_world = base_disp_world;
                if (domain.has_pn != 0u) {
                    float max_edge = max(
                        length(lp1 - lp0),
                        max(length(lp2 - lp1), length(lp0 - lp2))
                    );
                    r_world += 0.67 * max_edge * inst_scale * domain.pn_strength;
                }
                if (!triInLocalFrustum(local_planes, lp0, lp1, lp2, r_world)) {
                    valid = false;
                }
            }
        }

        bool all_in_front = valid && (min(pv[0].z, min(pv[1].z, pv[2].z)) > near_z);
        float3 tess_factors = valid ? getTessFactors(cam, pv, low_tess_dist, inv_dice_rate) : float3(0.0);
        float max_tf = max(tess_factors.x, max(tess_factors.y, tess_factors.z));

        bool can_dice = valid && all_in_front && (max_tf <= float(TESS_TABLE_IMMEDIATE_SIZE));
        bool needs_split = valid && !can_dice;

        uint dice_num_tris = 0u;
        if (can_dice) {
            uint3 vd = vi;
            TessellatedPatch tp;
            tp.init(cam, tess_factors, vd, true);
            dice_num_tris = tp.getNumTris();
            sTaskVertData[gtid] = (vd.x & 0xFFu)
                | ((vd.y & 0xFFu) << 8u)
                | ((vd.z & 0xFFu) << 16u)
                | ((t & 0xFFu) << 24u);
            sTaskPatch[gtid] = uint2(tp.table_offset, tp.pattern_verts_tris);
        }

        uint dice_producers = 0u;
        uint dice_tail = prepareDistFallback(gtid, dice_num_tris, dice_producers);
        if (dice_tail > 0u) {
            if (gtid == 0u) InterlockedAdd(args[CARGS_STAT_TESS_IMMEDIATE_TRIS], dice_tail);
            if (gtid < 32u) sPrevVert[gtid] = float3(0.0, 0.0, -1.0);
            GroupMemoryBarrierWithGroupSync();

            uint src_head = 0u;
            for (uint work_head = 0u; work_head < dice_tail; work_head += 32u) {
                uint src_lane, local_item, boundary_count;
                bool active = beginSliceFallback(
                    gtid, work_head, dice_tail, dice_producers, src_head,
                    src_lane, local_item, boundary_count
                );
                uint pdata = sTaskVertData[src_lane];
                uint v_i0 = pdata & 0xFFu;
                uint v_i1 = (pdata >> 8u) & 0xFFu;
                uint v_i2 = (pdata >> 16u) & 0xFFu;
                uint base_tri = (pdata >> 24u) & 0xFFu;

                TessellatedPatch tp;
                uint2 raw_tp = sTaskPatch[src_lane];
                tp.table_offset = raw_tp.x;
                tp.pattern_verts_tris = raw_tp.y;

                float3 my_vert = float3(0.0, 0.0, -1.0);
                if (active) {
                    float3 bary = tp.getVert(cam, local_item);
                    float4 p0u = sPosU[v_i0], p1u = sPosU[v_i1], p2u = sPosU[v_i2];
                    float4 n0v = sNrmV[v_i0], n1v = sNrmV[v_i1], n2v = sNrmV[v_i2];
                    float2 uv0 = need_uv ? float2(p0u.w, n0v.w) : float2(0.0);
                    float2 uv1 = need_uv ? float2(p1u.w, n1v.w) : float2(0.0);
                    float2 uv2 = need_uv ? float2(p2u.w, n2v.w) : float2(0.0);
                    float4 clip = evaluateTessDomainState(
                        domain, model, mvp,
                        p0u.xyz, p1u.xyz, p2u.xyz,
                        n0v.xyz, n1v.xyz, n2v.xyz,
                        uv0, uv1, uv2,
                        bary
                    );
                    if (clip.w > 0.05) {
                        float inv_w = rcp(clip.w);
                        float2 px = (clip.xy * (0.5 * inv_w) + 0.5) * scr_sz;
                        float2 subpx = round(px * 256.0) * (1.0 / 256.0);
                        my_vert = float3(subpx, clip.z * inv_w);
                    }
                }
                if (gtid < 32u) sCurrVert[gtid] = my_vert;
                GroupMemoryBarrierWithGroupSync();

                if (active) {
                    uint3 tri_vi = tp.getIndexes(cam, local_item);
                    if (tri_vi.x != tri_vi.y && tri_vi.y != tri_vi.z && tri_vi.z != tri_vi.x) {
                        int rel_y = int(gtid) - int(local_item - tri_vi.y);
                        int rel_z = int(gtid) - int(local_item - tri_vi.z);
                        float3 vt0 = sCurrVert[gtid];
                        float3 vt1 = (rel_y >= 0) ? sCurrVert[uint(rel_y)] : sPrevVert[uint(rel_y + 32)];
                        float3 vt2 = (rel_z >= 0) ? sCurrVert[uint(rel_z)] : sPrevVert[uint(rel_z + 32)];
                        if (min(vt0.z, min(vt1.z, vt2.z)) > 0.0) {
                            uint vis_id = packVisDagTri(pc.pass_bit, cluster_slot | VIS_DAG_SOFT_BIT, base_tri);
                            rasterizeTri24_8_fast(
                                vis64, scr_w, scr_h,
                                vt0.xy, vt1.xy, vt2.xy,
                                vt0.z, vt1.z, vt2.z,
                                two_sided, flip_winding, hlod, vis_id
                            );
                        }
                    }
                }
                GroupMemoryBarrierWithGroupSync();
                if (gtid < 32u) sPrevVert[gtid] = sCurrVert[gtid];
                GroupMemoryBarrierWithGroupSync();
                src_head += boundary_count;
            }
        }

        uint split_num_tris = 0u;
        if (needs_split) {
            float3 split_tf = clamp(
                getSplitFactors(tess_factors),
                float3(1.0),
                float3(float(TESS_TABLE_IMMEDIATE_SIZE))
            );
            TessellatedPatch tp;
            uint3 perm = uint3(0u, 1u, 2u);
            tp.init(cam, split_tf, perm, false);
            split_num_tris = tp.getNumTris();
            sSplitMeta[gtid] = (t & 0x7Fu) | (perm.x << 8u) | (perm.y << 10u) | (perm.z << 12u);
            sTaskPatch[gtid] = uint2(tp.table_offset, tp.pattern_verts_tris);
        }

        uint split_producers = 0u;
        uint split_tail = prepareDistFallback(gtid, split_num_tris, split_producers);
        if (split_tail > 0u) {
            if (gtid == 0u) {
                uint batch_base = 0u;
                InterlockedAdd(args[state_word], split_tail, batch_base);
                uint accepted = min(split_tail, pc.max_split_patches - min(batch_base, pc.max_split_patches));
                if (accepted < split_tail) {
                    uint ovf = split_tail - accepted;
                    InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 3u], ovf);
                    InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], ovf);
                }
                sTaskVertData[0] = batch_base;
            }
            GroupMemoryBarrierWithGroupSync();
            uint batch_base = sTaskVertData[0];

            uint src_head = 0u;
            for (uint work_head = 0u; work_head < split_tail; work_head += 32u) {
                uint src_lane, local_item, boundary_count;
                bool active = beginSliceFallback(
                    gtid, work_head, split_tail, split_producers, src_head,
                    src_lane, local_item, boundary_count
                );
                if (active) {
                    uint write_off = batch_base + work_head + gtid;
                    if (write_off < pc.max_split_patches) {
                        uint smeta = sSplitMeta[src_lane];
                        uint base_t = smeta & 0x7Fu;
                        uint p0 = (smeta >> 8u) & 3u;
                        uint p1 = (smeta >> 10u) & 3u;
                        uint p2 = (smeta >> 12u) & 3u;
                        TessellatedPatch tp;
                        uint2 raw_tp = sTaskPatch[src_lane];
                        tp.table_offset = raw_tp.x;
                        tp.pattern_verts_tris = raw_tp.y;
                        uint3 sub_vi = tp.getIndexes(cam, local_item);
                        split_queue[write_off] = uint4(
                            packPatchHeader(pc.pass_bit, cluster_slot, base_t),
                            encodePermutedVert(cam, tp.table_offset + sub_vi.x, p0, p1, p2),
                            encodePermutedVert(cam, tp.table_offset + sub_vi.y, p0, p1, p2),
                            encodePermutedVert(cam, tp.table_offset + sub_vi.z, p0, p1, p2)
                        );
                    }
                }
                GroupMemoryBarrierWithGroupSync();
                src_head += boundary_count;
            }
        }
    }
}
