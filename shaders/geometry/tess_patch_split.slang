// UE6-modeled 6-Level Recursive Patch Split + Per-Patch Frustum/HZB Culling (`NaniteSplit.usf`).
//
// Entry points:
// - `cs_seed_occluded`: Pass-2 recovery seeder copying Pass-1 HZB-occluded patches into Pass-2 SplitWorkQueue.
// - `cs_init_args`: Initializes Level-0 indirect dispatch record from `SplitWorkQueue` write count.
// - `cs_patch_split`: Executed up to 6 levels per phase (`Level = 0..5`):
//   1. Evaluates tight sub-patch local bounds expanded by Nießner & Loop (2021) normal-cone `displaceBounds()`.
//   2. Runs per-patch 5-plane Frustum + Two-Pass Hi-Z Occlusion Culling (storing Pass-1 occluded patches
//      into `OccludedPatches` for Pass-2 recovery!).
//   3. Leaf patches (`max(TessFactors) <= 14` or `IsLastLevel`): writes rotated `Encoded` back into
//      `SplitWorkQueue[QueueOffset]` and appends an 8-byte `(QueueOffset, Pattern)` ref to `VisiblePatches`.
//   4. Coarse patches (`max(TessFactors) > 14`): splits via regular `TessellationTable` (`<= 8`) and
//      distributes child 16-byte `FSplitPatch`es into `SplitWorkQueue` for `Level + 1`.
import core.common;
import geometry.ndag;
import core.skinning;
import geometry.tessellation;
#include "geometry/work_distribute_32.slang"

struct PatchSplitPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t materials_bda;
    uint64_t skin_mats_bda;
    uint64_t soft_tri_p1_bda;
    uint64_t soft_tri_p2_bda;
    uint64_t split_queue_bda;
    uint64_t occluded_patches_bda;
    uint64_t visible_patches_bda;
    uint64_t hiz_bda;
    uint64_t cluster_args_bda;
    uint     hiz_width;
    uint     hiz_height;
    uint     hiz_footer_offset;
    uint     level_pass_flags; // bits 0..7: level, bit 8: is_last_level, bit 9: pass_bit
    uint     max_split_patches;
    uint     max_visible_patches;
};

[[vk::push_constant]] ConstantBuffer<PatchSplitPush> pc;

// =============================================================================
// Entry 1: Seed Pass-2 SplitWorkQueue from Pass-1 HZB-Occluded Patches
// =============================================================================
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_seed_occluded(uint3 tid : SV_DispatchThreadID) {
    uint* args = (uint*)pc.cluster_args_bda;
    uint occ_count = min(args[CARGS_TESS_QUEUE_STATE + 1u], TESS_MAX_OCCLUDED_PATCHES);
    uint clamped = min(occ_count, pc.max_split_patches);
    if (tid.x == 0u) {
        args[CARGS_TESS_QUEUE_STATE + 2u] = clamped;
    }
    if (clamped == 0u) return;

    uint4* src = (uint4*)pc.occluded_patches_bda;
    uint4* dst = (uint4*)pc.split_queue_bda;
    uint stride = 128u * 64u;
    for (uint i = tid.x; i < clamped; i += stride) {
        dst[i] = src[i];
    }
}

// =============================================================================
// Entry 2: Initialize Level 0..6 PatchSplit Indirect Arguments
// =============================================================================
[shader("compute")]
[numthreads(32, 1, 1)]
void cs_init_args(uint3 gtid : SV_GroupThreadID) {
    uint lvl = gtid.x;
    if (lvl > TESS_MAX_PATCH_SPLIT_LEVELS) return;

    uint* args = (uint*)pc.cluster_args_bda;
    uint pass_bit = (pc.level_pass_flags >> 9u) & 1u;
    uint args_base = (pass_bit == 0u) ? CARGS_TESS_SPLIT_ARGS_P1 : CARGS_TESS_SPLIT_ARGS_P2;
    uint state_word = CARGS_TESS_QUEUE_STATE + (pass_bit == 0u ? 0u : 2u);
    uint off = args_base + lvl * TESS_PATCH_SPLIT_ARG_COUNT;

    if (lvl == 0u) {
        uint num_patches = min(args[state_word], pc.max_split_patches);
        args[off + 0u] = (num_patches + 31u) / 32u;
        args[off + 1u] = 1u;
        args[off + 2u] = 1u;
        args[off + 3u] = num_patches;
        args[off + 4u] = 0u;
    } else {
        args[off + 0u] = 0u;
        args[off + 1u] = 1u;
        args[off + 2u] = 1u;
        args[off + 3u] = 0u;
        args[off + 4u] = 0u;
    }
}

// =============================================================================
// Entry 3: Recursive 32-Thread PatchSplit Level (exact UE6 `NaniteSplit.usf`)
// =============================================================================
groupshared uint4 sParentEnc[32];
groupshared uint2 sParentPatch[32];

void loadPatchBaseTriangle(
    GpuCamera cam,
    SplitPatch sp,
    out GpuDrawInstance out_inst,
    out GpuMaterial out_mat,
    out float4x4 out_model,
    out float4x4 out_prev_model,
    out float3 out_base_p[3],
    out float3 out_base_n[3]
) {
    uint64_t jobs_bda = (sp.src_pass == 0u) ? pc.soft_tri_p1_bda : pc.soft_tri_p2_bda;
    uint4 job = unpackTriangleJob(((uint2*)jobs_bda)[sp.cluster_slot]);
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;

    out_inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4 tint_unused;
    resolveAssemblyEffectiveDual(
        cam, out_inst, pc.skin_mats_bda, job.w,
        eff_mesh, eff_mat_idx, out_model, out_prev_model, tint_unused
    );
    out_mat = ((GpuMaterial*)pc.materials_bda)[eff_mat_idx];

    uint64_t page_bda;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;
    fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);

    uint packed_tri = ((uint*)(page_bda + uint64_t(hdr.triangles_off)))[meshletTriangleOffset(m) + sp.tri_idx];
    uint m_voff = meshletVertexOffset(m);
    uint3 vi = uint3(
        m_voff + (packed_tri & 0xFFu),
        m_voff + ((packed_tri >> 8u) & 0xFFu),
        m_voff + ((packed_tri >> 16u) & 0xFFu)
    );
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;

    [unroll]
    for (uint k = 0u; k < 3u; ++k) {
        VertexData v = page_verts[vi[k]];
        float3 lp = v.pos;
        float3 ln = unpackVertexNormal(v.oct_normal);
        skinPositionNormal(out_inst, pc.skin_mats_bda, skin_bda, vi[k], lp, ln);
        out_base_p[k] = lp;
        out_base_n[k] = ln;
    }
}

bool evaluatePatchBoundsAndCull(
    GpuCamera cam,
    GpuDrawInstance inst,
    GpuMaterial mat,
    float4x4 model,
    float4x4 prev_model,
    SplitPatch sp,
    float3 base_p[3],
    float3 base_n[3],
    uint pass_bit,
    out float3 out_p_view[3],
    out float out_inst_scale,
    out bool out_occluded
) {
    float3 bmin = float3(1e30);
    float3 bmax = float3(-1e30);
    float3 avg_n = float3(0.0);
    float3 p_corner[3];
    float3 n_corner[3];
    float4x4 mv = preciseMul4x4(cam.view, model);

    [unroll]
    for (uint i = 0u; i < 3u; ++i) {
        float3 b = sp.bary[i];
        float3 p_loc = base_p[0] * b.x + base_p[1] * b.y + base_p[2] * b.z;
        float3 n_loc = normalize(base_n[0] * b.x + base_n[1] * b.y + base_n[2] * b.z + float3(0.0, 1e-6, 0.0));
        p_corner[i] = p_loc;
        n_corner[i] = n_loc;
        bmin = min(bmin, p_loc);
        bmax = max(bmax, p_loc);
        avg_n += n_loc;
        float3 pv = preciseMul4(mv, float4(p_loc, 1.0)).xyz;
        out_p_view[i] = float3(pv.x, pv.y, -pv.z);
    }
    avg_n = normalize(avg_n + float3(0.0, 1e-6, 0.0));
    float cone_cos = min(dot(avg_n, n_corner[0]), min(dot(avg_n, n_corner[1]), dot(avg_n, n_corner[2])));

    out_inst_scale = extentScale(model);
    float max_edge_len = max(
        length(p_corner[1] - p_corner[0]),
        max(length(p_corner[2] - p_corner[1]), length(p_corner[0] - p_corner[2]))
    );
    float disp_min, disp_max;
    materialDisplacementRange(mat, out_inst_scale, max_edge_len, disp_min, disp_max);

    // Exact UE6 Nießner & Loop (2021) Normal-Cone Displaced Bounds!
    displaceBounds(avg_n, cone_cos, disp_min, disp_max, bmin, bmax);

    float3 local_center = 0.5 * (bmin + bmax);
    float3 local_extent = 0.5 * (bmax - bmin);
    float3 world_center = mul(model, float4(local_center, 1.0)).xyz;
    float world_radius = length(transformAabbExtent(model, local_extent));

    // 1. Per-Patch 5-Plane Camera Frustum Culling
    bool visible = sphereVisibleFrustum(cam, world_center, world_radius);

    // 2. Per-Patch Two-Pass Hi-Z Occlusion Culling (mirrors UE6 `FBoxCull::FrustumHZB`
    //    using `prev_model` in Pass 1 so moving tessellated meshes never false-cull!)
    out_occluded = false;
    if (visible && (cam.culling_flags & DAG_CULL_CLUSTER_HIZ) != 0u) {
        bool main_pass = (pass_bit == 0u);
        if (!main_pass || historyValid(cam, inst)) {
            float3 hiz_center = main_pass
                ? mul(prev_model, float4(local_center, 1.0)).xyz
                : world_center;
            float hiz_radius = main_pass
                ? length(transformAabbExtent(prev_model, local_extent))
                : world_radius;
            out_occluded = sphereOccludedByHiZ(
                cam,
                pc.hiz_bda,
                pc.hiz_width,
                pc.hiz_height,
                pc.hiz_footer_offset,
                hiz_center,
                hiz_radius,
                main_pass
            );
        }
    }
    return visible;
}

void distributeChildPatches(
    GpuCamera cam,
    uint lane,
    uint num_children,
    uint* args,
    uint state_word,
    uint next_off,
    uint4* split_queue
) {
    uint producers = 0u;
    uint work_tail = prepareDistribution32(lane, num_children, producers);
    if (work_tail == 0u) return;

    uint src_head = 0u;
    for (uint work_head = 0u; work_head < work_tail; work_head += 32u) {
        uint src_lane, local_item, boundary_count;
        bool active = beginWorkSlice32(
            lane, work_head, work_tail, producers, src_head,
            src_lane, local_item, boundary_count
        );
        if (active) {
            uint4 parent_enc = sParentEnc[src_lane];
            SplitPatch sp;
            sp.decode(parent_enc);

            TessellatedPatch tp;
            uint2 raw_tp = sParentPatch[src_lane];
            tp.table_offset = raw_tp.x;
            tp.pattern_verts_tris = raw_tp.y;

            uint4 child_enc = encodeChildPatch(cam, parent_enc.x, sp, tp, local_item);

            bool valid_child = child_enc.y != child_enc.z
                && child_enc.z != child_enc.w
                && child_enc.w != child_enc.y
                && !(child_enc.y == parent_enc.y
                  && child_enc.z == parent_enc.z
                  && child_enc.w == parent_enc.w);
            if (valid_child) {
                uint child_cnt = WaveActiveCountBits(true);
                uint child_pref = WavePrefixCountBits(true);
                uint child_base = 0u;
                if (WaveIsFirstLane()) {
                    InterlockedAdd(args[state_word], child_cnt, child_base);
                    uint accepted = min(child_cnt, pc.max_split_patches - min(child_base, pc.max_split_patches));
                    if (accepted > 0u) {
                        uint next_base = 0u;
                        InterlockedAdd(args[next_off + 3u], accepted, next_base);
                        uint groups = (next_base + accepted + 31u) / 32u;
                        InterlockedMax(args[next_off + 0u], groups);
                    }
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

[shader("compute")]
[numthreads(32, 1, 1)]
void cs_patch_split(uint3 groupID : SV_GroupID, uint3 gtid3 : SV_GroupThreadID) {
    uint lane = gtid3.x;
    uint level = pc.level_pass_flags & 0xFFu;
    uint is_last_level = (pc.level_pass_flags >> 8u) & 1u;
    uint pass_bit = (pc.level_pass_flags >> 9u) & 1u;
    uint* args = (uint*)pc.cluster_args_bda;
    uint args_base = (pass_bit == 0u) ? CARGS_TESS_SPLIT_ARGS_P1 : CARGS_TESS_SPLIT_ARGS_P2;
    uint cur_off = args_base + level * TESS_PATCH_SPLIT_ARG_COUNT;
    uint next_off = args_base + (level + 1u) * TESS_PATCH_SPLIT_ARG_COUNT;

    uint num_patches = args[cur_off + 3u];
    uint level_start = args[cur_off + 4u];
    uint level_end = min(level_start + num_patches, pc.max_split_patches);

    if (groupID.x == 0u && lane == 0u) {
        args[next_off + 4u] = level_end;
        args[next_off + 1u] = 1u;
        args[next_off + 2u] = 1u;
    }

    uint start_idx = level_start + groupID.x * 32u;
    uint clamped_start = min(start_idx, level_end);
    uint clamped_end = min(start_idx + 32u, level_end);
    uint batch_size = clamped_end - clamped_start;
    if (batch_size == 0u) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4* split_queue = (uint4*)pc.split_queue_bda;
    uint2* visible_patches = (uint2*)pc.visible_patches_bda;
    uint4* occluded_patches = (uint4*)pc.occluded_patches_bda;
    uint vis_args_word = (pass_bit == 0u) ? CARGS_TESS_VISIBLE_PATCHES_P1 : CARGS_TESS_VISIBLE_PATCHES_P2;
    uint state_word = CARGS_TESS_QUEUE_STATE + (pass_bit == 0u ? 0u : 2u);

    uint num_children = 0u;
    if (lane < batch_size) {
        uint queue_offset = clamped_start + lane;
        uint4 encoded = split_queue[queue_offset];

        uint wave_cand = WaveActiveCountBits(true);
        if (WaveIsFirstLane()) {
            InterlockedAdd(args[CARGS_STAT_TESS_SPLIT_PATCHES], wave_cand);
        }

        SplitPatch sp;
        sp.decode(encoded);

        GpuDrawInstance inst;
        GpuMaterial mat;
        float4x4 model, prev_model;
        float3 base_p[3];
        float3 base_n[3];
        loadPatchBaseTriangle(cam, sp, inst, mat, model, prev_model, base_p, base_n);

        float3 p_view[3];
        float inst_scale;
        bool occluded;
        bool visible = evaluatePatchBoundsAndCull(
            cam, inst, mat, model, prev_model, sp, base_p, base_n, pass_bit,
            p_view, inst_scale, occluded
        );

        if (visible && occluded) {
            if (pass_bit == 0u) {
                uint occ_cnt = WaveActiveCountBits(true);
                uint occ_pref = WavePrefixCountBits(true);
                uint occ_base = 0u;
                if (WaveIsFirstLane()) {
                    InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 1u], occ_cnt, occ_base);
                    uint accepted = min(occ_cnt, TESS_MAX_OCCLUDED_PATCHES - min(occ_base, TESS_MAX_OCCLUDED_PATCHES));
                    if (accepted < occ_cnt) {
                        uint ovf = occ_cnt - accepted;
                        InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 3u], ovf);
                        InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], ovf);
                    }
                    InterlockedAdd(args[CARGS_STAT_TESS_OCCLUDED_PATCHES], occ_cnt);
                }
                uint occ_off = WaveReadLaneFirst(occ_base) + occ_pref;
                if (occ_off < TESS_MAX_OCCLUDED_PATCHES) {
                    occluded_patches[occ_off] = encoded;
                }
            }
        } else if (visible) {
            float low_tess_dist = calcDisplacementLowTessDistance(cam, mat, inst_scale);
            float inv_dice_rate = asfloat(mat.tess_extra.z);
            float3 tess_factors = getTessFactors(cam, p_view, low_tess_dist, inv_dice_rate);

            // Prevent infinite recursion when patch edges hit 15-bit barycentric quantization floor.
            float min_delta = 2.0 / float(TESS_BARYCENTRIC_MAX);
            [unroll]
            for (uint e = 0u; e < 3u; ++e) {
                float3 d = abs(sp.bary[e] - sp.bary[(e + 1u) % 3u]);
                if (max(d.x, max(d.y, d.z)) < min_delta) {
                    tess_factors[e] = 1.0;
                }
            }

            if (is_last_level != 0u) {
                tess_factors = min(tess_factors, float3(float(TESS_TABLE_SIZE)));
            }

            bool needs_split = max(tess_factors.x, max(tess_factors.y, tess_factors.z)) > float(TESS_TABLE_SIZE);
            if (needs_split) {
                tess_factors = clamp(
                    getSplitFactors(tess_factors),
                    float3(1.0),
                    float3(float(TESS_TABLE_IMMEDIATE_SIZE))
                );
            }

            TessellatedPatch tp;
            uint3 enc_bary = encoded.yzw;
            tp.init(cam, tess_factors, enc_bary, false);
            encoded.yzw = enc_bary;

            if (!needs_split) {
                // Leaf Visible Patch (UE6 `NANITE_TESSELLATION_PATCH_REFS = 1`):
                // Wave-coalesce queue reservation, indirect publish, and telemetry stats.
                uint vis_cnt = WaveActiveCountBits(true);
                uint vis_pref = WavePrefixCountBits(true);
                uint vis_base = 0u;
                if (WaveIsFirstLane()) {
                    InterlockedAdd(args[vis_args_word + 3u], vis_cnt, vis_base);
                    uint accepted = min(vis_cnt, pc.max_visible_patches - min(vis_base, pc.max_visible_patches));
                    if (accepted > 0u) {
                        publishGridIndirect(args + vis_args_word, vis_base + accepted - 1u);
                        InterlockedAdd(args[CARGS_STAT_TESS_VISIBLE_PATCHES], accepted);
                    }
                    if (accepted < vis_cnt) {
                        uint ovf = vis_cnt - accepted;
                        InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 3u], ovf);
                        InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], ovf);
                    }
                }
                uint vis_off = WaveReadLaneFirst(vis_base) + vis_pref;
                bool kept = vis_off < pc.max_visible_patches;
                if (kept) {
                    split_queue[queue_offset] = encoded;
                    visible_patches[vis_off] = uint2(queue_offset, tp.getPattern());
                }
                uint wave_tris = WaveActiveSum(kept ? tp.getNumTris() : 0u);
                if (WaveIsFirstLane() && wave_tris > 0u) {
                    InterlockedAdd(args[CARGS_STAT_TESS_PATCH_TRIS], wave_tris);
                }
            } else {
                num_children = tp.getNumTris();
                sParentEnc[lane] = encoded;
                sParentPatch[lane] = uint2(tp.table_offset, tp.pattern_verts_tris);
            }
        }
    }

    distributeChildPatches(cam, lane, num_children, args, state_word, next_off, split_queue);
}
