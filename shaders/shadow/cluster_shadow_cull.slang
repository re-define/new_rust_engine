// The receiver mask narrows as we descend. Each bit keeps an independent
// cut, including the horizon and retries of just one of the two queues.
import core.common;
import geometry.ndag;
import shadow.shadow_views;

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
    uint work_count;
    uint max_shadow_clusters;
    uint max_shadow_brick_jobs;
    uint retry;
    uint64_t tags_bda;
    uint64_t stats_bda;
    uint64_t wanted_bda;
    uint64_t work_bda;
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
        uint brick_count = meshletVertexCount(m);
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
            uint kept = min(wg_count, pc.max_shadow_brick_jobs - bslot);
            local_shadow_bricks += min(brick_count, kept * SHADOW_BRICKS_PER_JOB);
        }
    } else {
        uint64_t dst_bda = is_near ? pc.shadow_near_buf_bda : pc.shadow_far_buf_bda;
        uint args_base = is_near ? CARGS_SHADOW_NEAR_TRI : CARGS_SHADOW_FAR_TRI;
        uint s = 0u;
        InterlockedAdd(args[args_base + 3u], 1u, s);
        if (s < pc.max_shadow_clusters) {
            ((uint2*)dst_bda)[s] = packTriangleJob(inst_idx, mid, level, part_slot);
            local_shadow_tris += meshletTriangleCount(m);
        }
    }
}

void emitVisible(uint idx, uint slot, uint packed, uint active, DagPart d, GpuDrawInstance inst,
                 GpuCamera cam, GpuVsmFrame f, uint64_t* masks, inout uint4 totals) {
    uint64_t page;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;
    fetchPagedCluster(cam,packed,page,hdr,m);
    float error = m.cluster_error*d.lodScale;
    uint dirtyOffset = (vsmDynamic(inst) ? 2u : 1u) * VSM_LEVELS;
    uint* args = (uint*)pc.cluster_args_bda;
    float4 sphere = clusterBounds(d,inst,pc.skin_mats_bda,page,hdr,m);
    // Both orthographic shadow views use the same light axes (up to a sign).
    // Project a rigid meshlet's oriented box onto them. A long rail should
    // not dirty a square of pages. Skinning and voxels retain their envelopes.
    float2 extent = sphere.ww;
    if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0u &&
        (d.simple || !hasSkinPalette(inst,pc.skin_mats_bda))) {
        float3 s = mul(f.world_to_sun[0].xyz, (float3x3)d.model);
        float3 t = mul(f.world_to_sun[1].xyz, (float3x3)d.model);
        float2 box = float2(dot(abs(s),m.box_extent),dot(abs(t),m.box_extent));
        extent = min(extent,box+d.inflate+0.004);
    }
    float priority = 0.0;
    bool used = false;
    for (uint bits=active; bits!=0u; bits&=bits-1u) {
        uint level = firstbitlow(bits);
        float threshold = pc.retry != 0u ? 1e25 : shadowThreshold(cam,f,level);
        if (!selectCluster(m,error>threshold)) continue;
        // A large root can straddle many empty tiles. Filter the selected
        // cluster as well, using the same bias and filter guard as the root.
        if (level == VSM_LEVELS && !touchesFarReceiver(pc.wanted_bda,cam,sphere.xyz,extent)) continue;
        uint64_t pages = coverage(cam,f,level,sphere.xyz,extent);
        if ((pages & viewPages(masks,level,0u)) == 0ull) continue;
        used = true;
        if (error>threshold) priority = max(priority,error/max(threshold,1e-12));
        if ((pages & viewPages(masks,level,dirtyOffset)) == 0ull) continue;
        // Do not alter page demand or the selected LOD. Only the triangle
        // raster queue can drop work between sample locations.
        if ((m.flags & MESHLET_FLAG_VOXEL_BRICKS) == 0u &&
            !coversShadowSample(cam, f, level, sphere.xyz, extent)) continue;
        if (level == VSM_LEVELS)
            emitShadowCluster(idx,packed,slot,m,level,args,totals.y,totals.w);
        else
            emitShadowCluster(idx,packed,slot,m,level,args,totals.x,totals.z);
    }
    // Cached pages keep geometry resident, including across view boundaries.
    if (used) visibleClusterPage(cam,d.asset.runtime_asset_id,packed,m,priority>0.0,priority,true);
}

void publishStats(uint4 totals) {
    totals = WaveActiveSum(totals);
    if (WaveIsFirstLane()) {
        uint* stats = (uint*)pc.stats_bda;
        InterlockedAdd(stats[FB_NEAR_TRIS],totals.x);
        InterlockedAdd(stats[FB_FAR_TRIS],totals.y);
        InterlockedAdd(stats[FB_NEAR_BRICKS],totals.z);
        InterlockedAdd(stats[FB_FAR_BRICKS],totals.w);
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint ordinal : SV_GroupIndex) {
    uint* args = (uint*)pc.cluster_args_bda;
    uint count = min(args[CARGS_DAG_SHADOW_RANGES+3u],pc.work_count);
    uint4 record;
    if (!openRange(groupID,ordinal,pc.work_bda,count,record)) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.frame_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[record.x];
    uint64_t* masks = (uint64_t*)(pc.mapping_bda + uint64_t(VSM_TOTAL_PAGES * 4u));
    DagPart d;
    if (!openPart(cam,inst,pc.skin_mats_bda,record.w,(record.z & DAG_PART_SIMPLE)!=0u,d)) return;
    uint4 totals = 0u;
    emitVisible(record.x,record.w,record.y,record.z>>16u,d,inst,cam,f,masks,totals);
    publishStats(totals);
}

// Retries never depend on the intermediate queues. Even an exhausted node
// or range buffer can recover a complete root cut for both shadow views.
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_retry(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.work_count) return;
    uint idx = ((uint*)pc.work_bda)[tid.x];
    uint* args = (uint*)pc.cluster_args_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    uint64_t* masks = (uint64_t*)(pc.mapping_bda + uint64_t(VSM_TOTAL_PAGES * 4u));
    uint views = casterViews(masks,inst,args[CARGS_SHADOW_RETRY + 3u]);
    if (views == 0u) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.frame_bda;
    uint4 totals = 0u;
    uint asm_cnt = instAssemblyCount(inst);
    uint asm_off = instAssemblyOffset(inst);
    for (uint part=0u; part<max(1u,asm_cnt); ++part) {
        uint slot = asm_cnt==0u ? ASSEMBLY_PART_NONE : asm_off+part;
        DagPart d;
        if (!openPart(cam,inst,pc.skin_mats_bda,slot,simpleInstance(inst,slot),d)) continue;
        float4 b = nodeBounds(d,inst,pc.skin_mats_bda,dagNode(d,0u));
        uint active = visibleViews(cam,f,masks,pc.wanted_bda,b,views,1e30,true);
        if (active==0u) continue;
        uint end = min(d.asset.root_group_start+d.asset.root_group_count,d.asset.group_count);
        for (uint i=d.asset.root_group_start; i<end; ++i) {
            GpuClusterGroup group;
            if (!residentGroup(d,i,group)) continue;
            for (uint j=0u; j<(group.count_and_page & 0xffffu); ++j)
                emitVisible(idx,slot,group.resident_page_cluster+j,active,d,inst,cam,f,masks,totals);
        }
    }
    publishStats(totals);
}

// A truncated queue must never be rendered or left in the static cache.
// Retire the two queues of an affected view as a unit. Retry that view
// with root geometry and reject it only if even its root cut does not fit.
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_check(uint lane : SV_GroupIndex) {
    uint* args = (uint*)pc.cluster_args_bda;
    uint* stats = (uint*)pc.stats_bda;
    if (pc.retry != 0u && args[CARGS_SHADOW_RETRY + 3u] == 0u) return;
    const uint bases[4] = {CARGS_SHADOW_NEAR_BRICK, CARGS_SHADOW_FAR_BRICK,
                           CARGS_SHADOW_NEAR_TRI, CARGS_SHADOW_FAR_TRI};
    uint overflow = pc.retry==0u && args[CARGS_STAT_SHADOW_SPILL]!=0u ? 3u : 0u;
    [unroll] for (uint i = 0u; i < 4u; ++i) {
        uint jobs = args[bases[i] + 3u];
        uint cap = i < 2u ? pc.max_shadow_brick_jobs : pc.max_shadow_clusters;
        if (jobs > cap) overflow |= 1u << (i & 1u);
        if (lane == 0u && pc.retry == 0u) stats[FB_SHADOW_DEMAND + i] = jobs;
    }
    // Everyone has inspected the counts before lane zero clears them.
    DeviceMemoryBarrierWithGroupSync();
    if (lane == 0u) {
        if (pc.retry == 0u) {
            stats[FB_SHADOW_RETRY] = overflow;
            stats[FB_SHADOW_BRICK_LIMIT] = pc.max_shadow_brick_jobs;
            stats[FB_SHADOW_TRI_LIMIT] = pc.max_shadow_clusters;
            args[CARGS_SHADOW_RETRY] = overflow == 0u ? 0u : (pc.work_count + 63u) / 64u;
            args[CARGS_SHADOW_RETRY + 1u] = 1u;
            args[CARGS_SHADOW_RETRY + 2u] = 1u;
            args[CARGS_SHADOW_RETRY + 3u] = overflow;
        } else {
            stats[FB_SHADOW_DROPPED] = overflow;
        }
        // The preceding dispatch has finished allocating contiguous slots. Publish
        // each draw grid once, using the same row stride as both mesh shaders.
        // On a retry the untouched view retains its original count and grid.
        [unroll] for (uint i = 0u; i < 4u; ++i) {
            uint base = bases[i];
            bool affected = (overflow & (1u << (i & 1u))) != 0u;
            uint jobs = affected ? 0u : args[base + 3u];
            args[base] = min(jobs, MESH_ROW_GROUPS);
            args[base + 1u] = (jobs + MESH_ROW_GROUPS - 1u) / MESH_ROW_GROUPS;
            args[base + 2u] = jobs == 0u ? 0u : 1u;
            // Keep a failed root cut's demand for diagnostics.
            if (affected && pc.retry == 0u) args[base + 3u] = 0u;
        }
        if ((overflow & 1u) != 0u) { stats[FB_NEAR_TRIS] = 0u; stats[FB_NEAR_BRICKS] = 0u; }
        if ((overflow & 2u) != 0u) { stats[FB_FAR_TRIS] = 0u; stats[FB_FAR_BRICKS] = 0u; }
        args[CARGS_STAT_SHADOW_TRIS] = stats[FB_NEAR_TRIS] + stats[FB_FAR_TRIS];
        args[CARGS_STAT_SHADOW_BRICKS] = stats[FB_NEAR_BRICKS] + stats[FB_FAR_BRICKS];
        args[CARGS_STAT_SHADOW_NEAR_CLUSTERS] = (overflow & 1u) != 0u ? 0u : args[CARGS_SHADOW_NEAR_TRI + 3u];
        args[CARGS_STAT_SHADOW_FAR_CLUSTERS] = (overflow & 2u) != 0u ? 0u : args[CARGS_SHADOW_FAR_TRI + 3u];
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
