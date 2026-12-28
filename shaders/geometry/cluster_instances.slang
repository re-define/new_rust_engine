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

void seed(GpuCamera cam, GpuDrawInstance inst, uint idx, uint part, bool hierarchy) {
    uint* args = (uint*)pc.cluster_args_bda;
    DagPart d;
    if (!openPart(cam,inst,pc.skin_mats_bda,part,simpleInstance(inst,part),d)) return;
    GpuBvhNode root = dagNode(d,0u);
    float4 current = nodeBounds(d,inst,pc.skin_mats_bda,root);
    DagHiZ hiz = {pc.hiz_bda,pc.hiz_width,pc.hiz_height,pc.hiz_footer_offset};
    uint flags = d.simple ? DAG_SIMPLE : 0u;
    bool cellHidden = false;
    bool prev = historyValid(cam,inst) && (cam.culling_flags & DAG_CULL_INSTANCE_HIZ) != 0u;
    float4 historical = current;
    if (prev && !d.simple) {
        DagPart old = d;
        GpuDrawInstance prior = inst;
        previousPart(cam,prior,pc.skin_mats_bda,part,old);
        historical = nodeBounds(old,prior,pc.skin_mats_bda,root);
    }
    if (hierarchy && (cam.culling_flags & DAG_CULL_HIERARCHY) != 0u) {
        float4 cell = waveBounds(current);
        uint count = WaveActiveCountBits(true);
        bool rejected = false;
        if (WaveIsFirstLane()) rejected = !sphereInView(cam,cell);
        if (WaveReadLaneFirst(rejected)) {
            if (WaveIsFirstLane()) InterlockedAdd(args[CARGS_STAT_CELL_REJECT],count);
            return;
        }
        if (WaveActiveAllTrue(prev)) {
            float4 oldCell = waveBounds(historical);
            if (WaveIsFirstLane()) cellHidden = dagOccluded(cam,hiz,oldCell,true);
            cellHidden = WaveReadLaneFirst(cellHidden);
            if (cellHidden && WaveIsFirstLane()) InterlockedAdd(args[CARGS_STAT_CELL_HIZ],count);
        }
    }
    if (!sphereInView(cam,current)) return;
    if (cellHidden || (prev && dagOccluded(cam,hiz,historical,true))) {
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
[numthreads(DAG_CELL_WIDTH,1,1)]
void cs_main(uint3 tid:SV_DispatchThreadID) {
    if (tid.x >= pc.instance_count) return;
    uint idx = ((uint*)pc.dag_indices_bda)[tid.x];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint asm_cnt = instAssemblyCount(inst);
    if (asm_cnt == 0u) {
        seed(cam,inst,idx,ASSEMBLY_PART_NONE,true);
    } else {
        uint asm_off = instAssemblyOffset(inst);
        for (uint p=0u; p<asm_cnt; ++p)
            seed(cam,inst,idx,asm_off+p,false);
    }
}
