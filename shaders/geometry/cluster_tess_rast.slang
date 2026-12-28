// UE6-modeled Cluster Tessellation Rasterizer (`NaniteRasterizer.usf:563-660` + `NaniteDice.ush`).
//
// Processes each tessellated NDAG cluster in 32-thread batches (portable across Wave16/32/64):
// - Fast Path (`max(TessFactors) <= 8` & strictly in front of near plane):
//   Immediate Dice (`FDiceTask` + `DistributeWork` + 2×32 sliding vertex cache) writes
//   displaced micro-triangles directly into `VisBuffer64` with ZERO intermediate global queues!
// - Recursive Path (`max(TessFactors) > 8` or crossing near plane):
//   `FClusterSplitTask` splits coarse triangles into 16-byte `FSplitPatch`es in `SplitWorkQueue`
//   consumed by the 6-level recursive `tess_patch_split.slang` + `tess_patch_rasterize.slang`.
import core.common;
import geometry.ndag;
import core.skinning;
import geometry.tessellation;
#include "geometry/soft_rast_24_8.slang"
#include "geometry/work_distribute_32.slang"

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

// Compact cluster vertex cache (64 verts max per NDAG meshlet): packed oct normals save 1 KiB LDS!
groupshared float3 sLocalPos[DAG_MAX_VERTICES];
groupshared uint   sLocalNrm[DAG_MAX_VERTICES];
groupshared float2 sUv[DAG_MAX_VERTICES];
groupshared float3 sViewPos[DAG_MAX_VERTICES];

// Immediate-Dice sliding vertex cache & task payload buffers.
// `sPrevVert` is aliased for `FSplitPatch` encoding during the non-overlapping split phase (saves 512 B LDS).
groupshared uint   sTaskVertData[32];  // packed (v0 | (v1<<8) | (v2<<16) | (tri<<24))
groupshared uint2  sTaskPatch[32];     // (table_offset, pattern_verts_tris)
groupshared float4 sPrevVert[32];      // Immediate Dice: (subpx_x, subpx_y, rev_z, clip_w) | Split: asfloat(uint4)
groupshared float4 sCurrVert[32];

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
    rasterizeTri24_8_fast(
        vis64, scr_w, scr_h,
        vt0.xy, vt1.xy, vt2.xy,
        vt0.z, vt1.z, vt2.z,
        two_sided, flip_winding, hlod, vis_id
    );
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
        uint pvi = m_voff + i;
        VertexData v = page_verts[pvi];
        float3 lp = v.pos;
        uint packed_nrm = v.oct_normal;
        uint4 j;
        float4 w;
        if (loadSkinWeights(inst, pc.skin_mats_bda, skin_bda, pvi, j, w)) {
            float4x4 sm = blendedSkinMatrix(pc.skin_mats_bda, inst.skin_offset, j, w);
            lp = mul(sm, float4(v.pos, 1.0)).xyz;
            float3 ln = normalize(mul((float3x3)sm, unpackVertexNormal(packed_nrm)));
            int2 oct = int2(round(octEncode(ln) * 32767.0));
            packed_nrm = (uint(oct.x) & 65535u) | (uint(oct.y) << 16u);
        }
        float3 pv = mul(mv, float4(lp, 1.0)).xyz;
        sLocalPos[i] = lp;
        sLocalNrm[i] = packed_nrm;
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
            uint packed = m_tris[m_toff + t];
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
                uint src_lane, local_item, boundary_count;
                bool active = beginWorkSlice32(
                    lane, work_head, dice_tail, dice_producers, src_head,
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

                // Evaluate 1 new vertex per lane (`local_item`) using UE6 immediate-table cache invariant!
                float4 my_vert = float4(0.0, 0.0, -1.0, -1.0);
                if (active) {
                    float3 bary = tp.getVert(cam, local_item);
                    float4 clip = evaluateTessDomain(
                        cam, pc.vt_table_bda, mat, model, mvp,
                        inst_scale, low_tess_dist, inv_dice_rate,
                        sLocalPos[v_i0], sLocalPos[v_i1], sLocalPos[v_i2],
                        unpackVertexNormal(sLocalNrm[v_i0]),
                        unpackVertexNormal(sLocalNrm[v_i1]),
                        unpackVertexNormal(sLocalNrm[v_i2]),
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
            sPrevVert[lane] = asfloat(enc);
            sTaskPatch[lane] = uint2(tp.table_offset, tp.pattern_verts_tris);
        }

        uint split_producers = 0u;
        uint split_tail = prepareDistribution32(lane, split_num_tris, split_producers);
        if (split_tail > 0u) {
            uint src_head = 0u;
            for (uint work_head = 0u; work_head < split_tail; work_head += 32u) {
                uint src_lane, local_item, boundary_count;
                bool active = beginWorkSlice32(
                    lane, work_head, split_tail, split_producers, src_head,
                    src_lane, local_item, boundary_count
                );
                if (active) {
                    uint4 parent_enc = asuint(sPrevVert[src_lane]);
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
                        uint child_cnt = WaveActiveCountBits(true);
                        uint child_pref = WavePrefixCountBits(true);
                        uint child_base = 0u;
                        if (WaveIsFirstLane()) {
                            InterlockedAdd(args[state_word], child_cnt, child_base);
                            uint accepted = min(child_cnt, pc.max_split_patches - min(child_base, pc.max_split_patches));
                            if (accepted < child_cnt) {
                                uint ovf = child_cnt - accepted;
                                InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 3u], ovf);
                                InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], ovf);
                            }
                        }
                        uint write_off = WaveReadLaneFirst(child_base) + child_pref;
                        if (write_off < pc.max_split_patches) {
                            split_queue[write_off] = child_enc;
                        }
                    }
                }
                GroupMemoryBarrierWithGroupSync();
                src_head += boundary_count;
            }
        }
    }
}
