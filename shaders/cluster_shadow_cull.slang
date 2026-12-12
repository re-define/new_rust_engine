// Independent DAG cut per clipmap. Dispatch Y=5 is the distant cascade fallback.
import common;

struct ShadowCullPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t shadow_near_buf_bda;
    uint64_t shadow_far_buf_bda;
    uint64_t shadow_near_bricks_bda;
    uint64_t shadow_far_bricks_bda;
    uint64_t cluster_args_bda;
    uint64_t frame_bda;
    uint64_t mapping_bda;
    uint instance_count;
    uint max_shadow_clusters;
    uint max_shadow_brick_jobs;
    uint retry;
    uint64_t tags_bda;
    uint64_t stats_bda;
    uint64_t wanted_bda;
};
[[vk::push_constant]] ConstantBuffer<ShadowCullPush> pc;

void emitShadowCluster(
    uint inst_idx,
    uint mid,
    uint part_slot,
    GpuMeshlet m,
    uint level,
    uint* args,
    inout uint local_shadow_tris,
    inout uint local_shadow_bricks
) {
    bool is_near = level < VSM_LEVELS;
    if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u) {
        uint64_t dst_bda = is_near ? pc.shadow_near_bricks_bda : pc.shadow_far_bricks_bda;
        if (dst_bda == 0) return;
        uint args_base = is_near ? CARGS_SHADOW_NEAR_BRICK : CARGS_SHADOW_FAR_BRICK;
        uint brick_count = m.vertex_count;
        uint wg_count = (brick_count + SHADOW_BRICKS_PER_JOB - 1u) / SHADOW_BRICKS_PER_JOB;
        if (wg_count == 0u) return;
        uint bslot = 0u;
        InterlockedAdd(args[args_base + 3u], wg_count, bslot);
        uint4* sb = (uint4*)dst_bda;
        for (uint w = 0u; w < wg_count; ++w) {
            uint s = bslot + w;
            if (s < pc.max_shadow_brick_jobs) {
                sb[s] = uint4(inst_idx, mid, (level << 16u) | (w * SHADOW_BRICKS_PER_JOB), part_slot);
            }
        }
        if (bslot < pc.max_shadow_brick_jobs) {
            uint last_b = min(bslot + wg_count - 1u, pc.max_shadow_brick_jobs - 1u);
            publishMeshIndirect(args + args_base, last_b);
            local_shadow_bricks += min(brick_count, (last_b + 1u - bslot) * SHADOW_BRICKS_PER_JOB);
        }
    } else {
        uint64_t dst_bda = is_near ? pc.shadow_near_buf_bda : pc.shadow_far_buf_bda;
        uint args_base = is_near ? CARGS_SHADOW_NEAR_TRI : CARGS_SHADOW_FAR_TRI;
        uint s = 0u;
        InterlockedAdd(args[args_base + 3u], 1u, s);
        if (s < pc.max_shadow_clusters) {
            ((uint2*)dst_bda)[s] = packShadowTriangleJob(inst_idx, mid, level, part_slot);
            publishMeshIndirect(args + args_base, s);
            local_shadow_tris += m.triangle_count;
        }
    }
}

// Orthographic projection keeps the footprint of a caster on the same
// light rays regardless of its depth. Inflate for receiver normal bias,
// PCF and bilinear filtering, then intersect complete rows of tile bits.
bool touchesFarReceiver(GpuCamera cam, float3 center, float radius) {
    float2 uv = mul(cam.shadow_view_proj_far, float4(center, 1.0)).xy * 0.5 + 0.5;
    float pad = (radius + FAR_BIAS_MAX) / (2.0 * cam.shadow_cascade_params.y)
              + (FAR_PCF_RADIUS + 1.0) / float(FAR_SHADOW_RES);
    if (any(uv + pad < 0.0) || any(uv - pad > 1.0)) return false;
    uint2 lo = farReceiverTile(uv - pad);
    uint2 hi = farReceiverTile(uv + pad);
    uint* mask = ((uint*)pc.wanted_bda) + VSM_MASK_WORDS;
    for (uint w = lo.x >> 5u; w <= (hi.x >> 5u); ++w) {
        uint left = max(lo.x, w * 32u) - w * 32u;
        uint right = min(hi.x - w * 32u, 31u);
        uint columns = (0xffffffffu << left) & (0xffffffffu >> (31u - right));
        for (uint y = lo.y; y <= hi.y; ++y)
            if ((mask[y * (FAR_RECEIVER_SIDE / 32u) + w] & columns) != 0u) return true;
    }
    return false;
}

uint64_t coverage(GpuCamera cam, GpuVsmFrame f, uint level, float3 center, float radius) {
    if (level == VSM_LEVELS) {
        float2 uv = mul(cam.shadow_view_proj_far, float4(center, 1.0)).xy;
        return all(abs(uv) <= 1.0 + radius / cam.shadow_cascade_params.y) ? 1ull : 0ull;
    }
    float2 xy = mul(f.world_to_sun, float4(center + cam.camera_world_pos.xyz, 1.0)).xy;
    return vsmCoverage(f, level, xy, radius);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint idx = tid.x;
    uint level = tid.y;
    if (idx >= pc.instance_count) return;
    uint* args = (uint*)pc.cluster_args_bda;
    // Remap a far-only retry to one workgroup row. A near-only retry
    // dispatches only the clipmaps. The other queues remain untouched.
    if (pc.retry != 0u && args[143] == 2u) level = VSM_LEVELS;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    bool far = level == VSM_LEVELS;
    if (instIsTombstone(inst) || (instFlags(inst) & (far ? INST_FLAG_CAST_SHADOW_FAR : INST_FLAG_CAST_SHADOW_NEAR)) == 0u) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.frame_bda;
    uint64_t wanted = 1ull;
    uint64_t dirty = 1ull;
    float threshold = cam.shadow_cascade_params.w;
    if (!far) {
        uint64_t* masks = (uint64_t*)(pc.mapping_bda + uint64_t(VSM_TOTAL_PAGES * 4u));
        wanted = masks[level];
        dirty = masks[level + (vsmDynamic(inst) ? 10u : 5u)];
        threshold = cam.shadow_cascade_params.z * vsmPageWidth(f, level) / vsmPageWidth(f, 0u);
    }
    if (pc.retry != 0u) {
        // A complete root cut, independent of the order of atomic reservations.
        threshold = 1e25;
    }
    float radius = max(inst.bounds_sphere.w, 0.5) + 0.75;
    float3 objectCenter = instBoundsCenterRel(inst, cam);
    if (far) {
        if (!touchesFarReceiver(cam, objectCenter, radius)) return;
    } else if ((coverage(cam, f, level, objectCenter, radius) & wanted) == 0ull) return;

    uint tris = 0u, bricks = 0u;
    for (uint part = 0u; part < max(1u, inst.assembly_transform_count); ++part) {
        uint partSlot = inst.assembly_transform_count == 0u ? ASSEMBLY_PART_NONE : inst.assembly_transform_offset + part;
        GpuMeshTableEntry mesh;
        uint material;
        float4x4 model, lodModel;
        resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, partSlot, mesh, material, model, lodModel);
        if (mesh.cluster_asset_bda == 0) continue;
        GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
        if (asset.bvh_node_count == 0u) continue;
        float scale = modelMaxScale(lodModel);
        GpuBvhNode* nodes = (GpuBvhNode*)asset.bvh_bda;
        GpuClusterGroup* groups = (GpuClusterGroup*)asset.groups_bda;
        // Eight-way tree, at most eight levels, at most 1+7*7 stack entries.
        uint stack[64];
        uint sp = 1u;
        stack[0] = 0u;
        while (sp > 0u) {
            GpuBvhNode node = nodes[stack[--sp]];
            if (node.max_error * scale <= threshold) continue;
            float3 center;
            float r;
            skinBvhNodeBounds(pc.skin_mats_bda, inst, model, node, center, r);
            uint64_t pages = coverage(cam, f, level, center, r);
            if ((pages & wanted) == 0ull) continue;
            if (node.child_count > 0u) {
                for (uint j = 0u; j < node.child_count && sp < 64u; ++j)
                    stack[sp++] = node.first_child_or_group + j;
                continue;
            }
            if (node.first_child_or_group >= asset.group_count) continue;
            GpuClusterGroup group = groups[node.first_child_or_group];
            if (group.resident_page_cluster == PHYS_PAGE_INVALID || group.parent_error * scale <= threshold) continue;
            bool used = false;
            for (uint j = 0u; j < (group.count_and_page & 0xffffu); ++j) {
                uint packed = group.resident_page_cluster + j;
                uint64_t addr;
                GpuGeomPageHeader hdr;
                GpuMeshlet m;
                fetchPagedCluster(cam, packed, addr, hdr, m);
                float error = m.cluster_error * scale;
                if (error > threshold && (m.flags & MESHLET_FLAG_STREAMING_LEAF) == 0u) continue;
                float3 cc;
                float cr;
                skinClusterBounds(pc.skin_mats_bda, inst, model, addr, hdr, m, cc, cr);
                uint64_t clusterPages = coverage(cam, f, level, cc, cr);
                if ((clusterPages & wanted) == 0ull) continue;
                used = true;
                if (error > threshold)
                    emitGeomPageRequest(cam, asset.runtime_asset_id, m.flags >> 16u, error / threshold, true);
                // Cached pages still keep their geometry hot and can request a finer cut.
                if ((clusterPages & dirty) != 0ull)
                    emitShadowCluster(idx, packed, partSlot, m, level, args, tris, bricks);
            }
            if (used) markGeomPageUsed(cam, group.resident_page_cluster);
        }
    }
    tris = WaveActiveSum(tris);
    bricks = WaveActiveSum(bricks);
    if (WaveIsFirstLane()) {
        // Per-view scratch in the cleared feedback packet. Do not charge
        // retired work to a successfully retried frame.
        uint* stats = (uint*)pc.stats_bda;
        InterlockedAdd(stats[18u + uint(far)], tris);
        InterlockedAdd(stats[20u + uint(far)], bricks);
    }
}

// A truncated queue must never be rendered or left in the static cache.
// Retire the two queues of an affected view as a unit. Retry that view
// with root geometry and reject it only if even its root cut does not fit.
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_check(uint lane : SV_GroupIndex) {
    uint* args = (uint*)pc.cluster_args_bda;
    uint* stats = (uint*)pc.stats_bda;
    if (pc.retry != 0u && args[143] == 0u) return;
    const uint bases[4] = {CARGS_SHADOW_NEAR_BRICK, CARGS_SHADOW_FAR_BRICK,
                           CARGS_SHADOW_NEAR_TRI, CARGS_SHADOW_FAR_TRI};
    uint overflow = 0u;
    [unroll] for (uint i = 0u; i < 4u; ++i) {
        uint jobs = args[bases[i] + 3u];
        uint cap = i < 2u ? pc.max_shadow_brick_jobs : pc.max_shadow_clusters;
        if (jobs > cap) overflow |= 1u << (i & 1u);
        if (lane == 0u && pc.retry == 0u) stats[10u + i] = jobs;
    }
    // Everyone has inspected the counts before lane zero clears them.
    DeviceMemoryBarrierWithGroupSync();
    if (lane == 0u) {
        if (pc.retry == 0u) {
            stats[14] = overflow;
            stats[15] = pc.max_shadow_brick_jobs;
            stats[16] = pc.max_shadow_clusters;
            args[140] = overflow == 0u ? 0u : (pc.instance_count + 63u) / 64u;
            args[141] = ((overflow & 1u) != 0u ? VSM_LEVELS : 0u) + (overflow >> 1u);
            args[142] = 1u;
            args[143] = overflow;
        } else {
            stats[17] = overflow;
        }
        if (overflow != 0u) {
            [unroll] for (uint i = 0u; i < 4u; ++i) {
                bool affected = (overflow & (1u << (i & 1u))) != 0u;
                if (affected) {
                    args[bases[i]] = 0u;
                    args[bases[i] + 1u] = 0u;
                    args[bases[i] + 2u] = 0u;
                    if (pc.retry == 0u) args[bases[i] + 3u] = 0u;
                }
            }
            if ((overflow & 1u) != 0u) { stats[18] = 0u; stats[20] = 0u; }
            if ((overflow & 2u) != 0u) { stats[19] = 0u; stats[21] = 0u; }
        }
        args[CARGS_STAT_SHADOW_TRIS] = stats[18] + stats[19];
        args[CARGS_STAT_SHADOW_BRICKS] = stats[20] + stats[21];
        args[CARGS_STAT_SHADOW_NEAR_CL] = (overflow & 1u) != 0u ? 0u : args[CARGS_SHADOW_NEAR_TRI + 3u];
        args[CARGS_STAT_SHADOW_FAR_CL] = (overflow & 2u) != 0u ? 0u : args[CARGS_SHADOW_FAR_TRI + 3u];
    }
    // Only a near retry changes the projection cut of cached VSM pages.
    if ((overflow & 1u) == 0u) return;
    uint* mapping = (uint*)pc.mapping_bda;
    int4* tags = (int4*)pc.tags_bda;
    for (uint id = lane; id < VSM_TOTAL_PAGES; id += 64u) {
        uint entry = mapping[id];
        if (pc.retry == 0u && (entry & VSM_WRITE_STATIC) != 0u)
            tags[(entry & 0xffffu) - 1u].z = 0;
        if (pc.retry != 0u)
            mapping[id] = 0u;
    }
}
