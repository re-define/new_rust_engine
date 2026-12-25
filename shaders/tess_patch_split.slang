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
import common;
import ndag;
import skinning;
import tessellation;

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
[numthreads(8, 1, 1)]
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
groupshared uint  sWorkAccum[32];
groupshared uint  sWorkSource[32];
groupshared uint  sWorkBoundary[32];
groupshared uint4 sParentEnc[32];
groupshared uint2 sParentPatch[32];

uint prepareDistributionSplit32(uint lane, uint num_items, out uint out_active_producers) {
    sWorkAccum[lane] = num_items;
    sWorkBoundary[lane] = (num_items > 0u) ? 1u : 0u;
    GroupMemoryBarrierWithGroupSync();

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

uint prefixSumBoundarySplit32(uint lane, out uint out_total) {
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

        uint64_t jobs_bda = (sp.src_pass == 0u) ? pc.soft_tri_p1_bda : pc.soft_tri_p2_bda;
        uint4 job = unpackTriangleJob(((uint2*)jobs_bda)[sp.cluster_slot]);
        uint inst_idx = job.x;
        uint meshlet_idx = job.y;

        GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
        GpuMeshTableEntry eff_mesh;
        uint eff_mat_idx;
        float4x4 model;
        float4x4 prev_model;
        float4 tint_unused;
        resolveAssemblyEffectiveDual(
            cam, inst, pc.skin_mats_bda, job.w,
            eff_mesh, eff_mat_idx, model, prev_model, tint_unused
        );
        GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[eff_mat_idx];

        uint64_t page_bda;
        GpuGeomPageHeader hdr;
        GpuMeshlet m;
        fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);

        uint packed_tri = ((uint*)(page_bda + uint64_t(hdr.triangles_off)))[m.triangle_offset + sp.tri_idx];
        uint3 vi = uint3(
            m.vertex_offset + (packed_tri & 0xFFu),
            m.vertex_offset + ((packed_tri >> 8u) & 0xFFu),
            m.vertex_offset + ((packed_tri >> 16u) & 0xFFu)
        );
        VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
        uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;

        float3 base_p[3];
        float3 base_n[3];
        [unroll]
        for (uint k = 0u; k < 3u; ++k) {
            VertexData v = page_verts[vi[k]];
            float3 lp = v.pos;
            float3 ln = unpackVertexNormal(v.oct_normal);
            uint4 sj;
            float4 sw;
            if (loadSkinWeights(inst, pc.skin_mats_bda, skin_bda, vi[k], sj, sw)) {
                float4x4 sm = blendedSkinMatrix(pc.skin_mats_bda, inst.skin_offset, sj, sw);
                lp = mul(sm, float4(v.pos, 1.0)).xyz;
                ln = normalize(mul((float3x3)sm, ln));
            }
            base_p[k] = lp;
            base_n[k] = ln;
        }

        // Compute sub-patch corners, local AABB, view positions, and normal cone!
        float3 bmin = float3(1e30);
        float3 bmax = float3(-1e30);
        float3 avg_n = float3(0.0);
        float3 p_corner[3];
        float3 n_corner[3];
        float3 p_view[3];
        float4x4 mv = mul(cam.view, model);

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
            float3 pv = mul(mv, float4(p_loc, 1.0)).xyz;
            p_view[i] = float3(pv.x, pv.y, -pv.z);
        }
        avg_n = normalize(avg_n + float3(0.0, 1e-6, 0.0));
        float cone_cos = min(dot(avg_n, n_corner[0]), min(dot(avg_n, n_corner[1]), dot(avg_n, n_corner[2])));

        float inst_scale = extentScale(model);
        float max_edge_len = max(
            length(p_corner[1] - p_corner[0]),
            max(length(p_corner[2] - p_corner[1]), length(p_corner[0] - p_corner[2]))
        );
        float disp_min, disp_max;
        materialDisplacementRange(mat, inst_scale, max_edge_len, disp_min, disp_max);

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
        bool occluded = false;
        if (visible && (cam.culling_flags & DAG_CULL_CLUSTER_HIZ) != 0u) {
            bool main_pass = (pass_bit == 0u);
            if (!main_pass || historyValid(cam, inst)) {
                float3 hiz_center = main_pass
                    ? mul(prev_model, float4(local_center, 1.0)).xyz
                    : world_center;
                float hiz_radius = main_pass
                    ? length(transformAabbExtent(prev_model, local_extent))
                    : world_radius;
                occluded = sphereOccludedByHiZ(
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

        if (visible && occluded) {
            if (pass_bit == 0u) {
                uint occ_off = 0u;
                InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 1u], 1u, occ_off);
                if (occ_off < TESS_MAX_OCCLUDED_PATCHES) {
                    occluded_patches[occ_off] = encoded;
                }
                InterlockedAdd(args[CARGS_STAT_TESS_OCCLUDED_PATCHES], 1u);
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
                // Store rotated `encoded` back in `SplitWorkQueue[queue_offset]` and emit 8-byte ref!
                uint vis_off = 0u;
                InterlockedAdd(args[vis_args_word + 3u], 1u, vis_off);
                if (vis_off < pc.max_visible_patches) {
                    split_queue[queue_offset] = encoded;
                    visible_patches[vis_off] = uint2(queue_offset, tp.getPattern());
                    publishGridIndirect(args + vis_args_word, vis_off);
                    InterlockedAdd(args[CARGS_STAT_TESS_VISIBLE_PATCHES], 1u);
                    InterlockedAdd(args[CARGS_STAT_TESS_PATCH_TRIS], tp.getNumTris());
                } else {
                    InterlockedAdd(args[CARGS_TESS_QUEUE_STATE + 3u], 1u);
                    InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], 1u);
                }
            } else {
                num_children = tp.getNumTris();
                sParentEnc[lane] = encoded;
                sParentPatch[lane] = uint2(tp.table_offset, tp.pattern_verts_tris);
            }
        }
    }

    // Distribute recursive child patches into `SplitWorkQueue` for `Level + 1`!
    uint producers = 0u;
    uint work_tail = prepareDistributionSplit32(lane, num_children, producers);
    if (work_tail == 0u) return;

    uint src_head = 0u;
    for (uint work_head = 0u; work_head < work_tail; work_head += 32u) {
        sWorkBoundary[lane] = 0u;
        GroupMemoryBarrierWithGroupSync();

        if (lane < producers) {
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
        uint prefix = prefixSumBoundarySplit32(lane, boundary_count);

        bool active = (work_head + lane) < work_tail;
        if (active) {
            uint q_idx = min(src_head + prefix, producers - 1u);
            uint src_lane = sWorkSource[q_idx];
            uint first_item = (q_idx > 0u) ? sWorkAccum[q_idx - 1u] : 0u;
            uint local_item = work_head + lane - first_item;

            uint4 parent_enc = sParentEnc[src_lane];
            SplitPatch sp;
            sp.decode(parent_enc);

            TessellatedPatch tp;
            uint2 raw_tp = sParentPatch[src_lane];
            tp.table_offset = raw_tp.x;
            tp.pattern_verts_tris = raw_tp.y;

            uint3 sub_vi = tp.getIndexes(cam, local_item);
            uint4 child_enc;
            child_enc.x = parent_enc.x;
            child_enc.y = encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.x)));
            child_enc.z = encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.y)));
            child_enc.w = encodeBarycentrics(sp.transformBary(tp.getVert(cam, sub_vi.z)));

            bool valid_child = child_enc.y != child_enc.z
                && child_enc.z != child_enc.w
                && child_enc.w != child_enc.y
                && !(child_enc.y == parent_enc.y
                  && child_enc.z == parent_enc.z
                  && child_enc.w == parent_enc.w);
            if (valid_child) {
                uint write_off = 0u;
                InterlockedAdd(args[state_word], 1u, write_off);
                if (write_off < pc.max_split_patches) {
                    split_queue[write_off] = child_enc;
                    uint next_total = 0u;
                    InterlockedAdd(args[next_off + 3u], 1u, next_total);
                    uint groups = (next_total + 1u + 31u) / 32u;
                    InterlockedMax(args[next_off + 0u], groups);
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
