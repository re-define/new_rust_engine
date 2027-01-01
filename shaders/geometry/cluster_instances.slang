// Instance hierarchy (Morton cell -> instance -> assembly part) and root dispatch.
import core.common;
import geometry.ndag;

struct ClusterInstPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t bvh_nodes_0_bda;
    uint64_t out_candidates_bda;
    uint64_t cluster_args_bda;
    uint64_t dag_indices_bda;
    uint64_t deferred_bda;
    uint64_t hiz_bda;
    uint instance_count;
    uint max_bvh_nodes;
    uint max_candidates;
    uint hiz_width;
    uint hiz_height;
    uint hiz_footer_offset;
};
[[vk::push_constant]] ConstantBuffer<ClusterInstPush> pc;

// Dispatch-uniform Hi-Z footer and NPOT mip table hoisted once per 128-thread workgroup.
groupshared HiZUniformHeader sHiZ;
groupshared uint2            sHiZMip[16];

bool occludedByHiZFast(GpuCamera cam, float4 sphere) {
    if (sHiZ.valid == 0u || sphere.w > 92.0 || length(sphere.xyz) < (sphere.w + 4.5)) return false;
    uint2 a, b;
    float nearest_z;
    if (!projectHiZSphereRect(
        sHiZ.vp, sphere.xyz + sHiZ.rebase_delta, sphere.w,
        uint2(pc.hiz_width, pc.hiz_height),
        0.5 * float2(cam.screen_and_counts.xy),
        a, b, nearest_z
    )) {
        return false;
    }
    uint mip = hizMipForRect(a, b, sHiZ.max_mip);
    a >>= mip;
    b >>= mip;
    uint2 mi = sHiZMip[mip];
    float farthest = hizFetch4Tap((float*)pc.hiz_bda, mi.x, mi.y, a, b);
    return (nearest_z + 0.000012) < farthest;
}

float4 evalHistoricalBounds(GpuCamera cam, GpuDrawInstance inst, uint part, DagPart d, GpuBvhNode root) {
    if (d.simple || (!instHasPrevModel(inst) && inst.skin_offset == 0xffffffffu)) {
        return nodeBounds(d, inst, pc.skin_mats_bda, root);
    }
    DagPart old = d;
    GpuDrawInstance prior = inst;
    previousPart(cam, prior, pc.skin_mats_bda, part, old);
    return nodeBounds(old, prior, pc.skin_mats_bda, root);
}

void seed<let HIERARCHY : bool>(GpuCamera cam, GpuDrawInstance inst, uint idx, uint part) {
    // A fully covered source is still a caster. No primary pixel can pass
    // its rank test, so avoid traversing its entire DAG a second time.
    if (hlodMask(inst) == 128u) return;
    uint* args = (uint*)pc.cluster_args_bda;
    DagPart d;
    if (!openPart(cam,inst,pc.skin_mats_bda,part,simpleInstance(inst,part),d)) return;
    GpuBvhNode root = dagNode(d,0u);
    float4 current = nodeBounds(d,inst,pc.skin_mats_bda,root);
    uint flags = d.simple ? DAG_SIMPLE : 0u;
    bool cellHidden = false;
    bool prev = historyValid(cam,inst) && (cam.culling_flags & DAG_CULL_INSTANCE_HIZ) != 0u;
    float4 historical = current;
    bool has_historical = d.simple || (!instHasPrevModel(inst) && inst.skin_offset == 0xffffffffu);

    if (HIERARCHY && (cam.culling_flags & DAG_CULL_HIERARCHY) != 0u) {
        float4 cell = waveBounds(current);
        uint count = WaveActiveCountBits(true);
        bool rejected = false;
        if (WaveIsFirstLane()) rejected = !sphereInView(cam,cell);
        if (WaveReadLaneFirst(rejected)) {
            if (WaveIsFirstLane()) InterlockedAdd(args[CARGS_STAT_CELL_REJECT],count);
            return;
        }
        if (WaveActiveAllTrue(prev)) {
            if (!has_historical) {
                historical = evalHistoricalBounds(cam, inst, part, d, root);
                has_historical = true;
            }
            float4 oldCell = waveBounds(historical);
            if (WaveIsFirstLane()) cellHidden = occludedByHiZFast(cam, oldCell);
            cellHidden = WaveReadLaneFirst(cellHidden);
            if (cellHidden && WaveIsFirstLane()) InterlockedAdd(args[CARGS_STAT_CELL_HIZ],count);
        }
    }
    if (!sphereInView(cam,current)) return;
    if (!cellHidden && prev && !has_historical) {
        historical = evalHistoricalBounds(cam, inst, part, d, root);
    }
    if (cellHidden || (prev && occludedByHiZFast(cam, historical))) {
        queueNode(args,CARGS_BVH_RECOVERY_BASE,pc.deferred_bda,uint4(idx,0u,part,flags|DAG_RETEST_INSTANCE),
                  pc.max_bvh_nodes,cam.expansion_groups);
        uint n = WaveActiveCountBits(true);
        if (WaveIsFirstLane()) InterlockedAdd(args[CARGS_STAT_INSTANCE_DEFER],n);
        return;
    }
    if (rootCut(cam,d,root)) {
        queueRoot(args,CARGS_CAND_PASS1,pc.out_candidates_bda,pc.max_candidates,idx,part,d);
    } else {
        queueNode(args,CARGS_BVH_MAIN_BASE,pc.bvh_nodes_0_bda,uint4(idx,0u,part,flags),
                  pc.max_bvh_nodes,cam.expansion_groups);
    }
}

[shader("compute")]
[numthreads(DAG_CELL_WIDTH * 4, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID, uint gtid : SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    if (gtid == 0u) {
        sHiZ = loadHiZUniformHeader(
            cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset, true
        );
        if (sHiZ.valid != 0u) {
            uint2 sz = uint2(pc.hiz_width, pc.hiz_height);
            uint off = 0u;
            for (uint m = 0u; m < 16u; ++m) {
                sHiZMip[m] = uint2(off, sz.x);
                off += sz.x * sz.y;
                if (sz.x == 1u && sz.y == 1u) break;
                sz = (sz + 1u) >> 1u;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.instance_count) return;
    uint idx = ((uint*)pc.dag_indices_bda)[tid.x];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    uint asm_cnt = instAssemblyCount(inst);
    if (asm_cnt == 0u) {
        seed<true>(cam,inst,idx,ASSEMBLY_PART_NONE);
    } else {
        uint asm_off = instAssemblyOffset(inst);
        for (uint p=0u; p<asm_cnt; ++p)
            seed<false>(cam,inst,idx,asm_off+p);
    }
}
