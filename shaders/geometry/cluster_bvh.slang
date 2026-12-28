// One-level bulk traversal or two levels within a 64-lane group. No intermediate
// node writes in the latter case. Only loaded, internal slices may be skipped.
import core.common;
import geometry.ndag;

struct ClusterBvhPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t in_nodes_bda;
    uint64_t out_nodes_bda;
    uint64_t out_candidates_bda;
    uint64_t cluster_args_bda;
    uint64_t hiz_bda;
    uint64_t deferred_nodes_bda;
    uint in_args_word;
    uint out_args_word;
    uint max_out_nodes;
    uint max_candidates;
    uint hiz_width;
    uint hiz_height;
    uint hiz_footer_offset;
    uint pass_mode;
};
[[vk::push_constant]] ConstantBuffer<ClusterBvhPush> pc;

[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 groupID : SV_GroupID, uint ordinal : SV_GroupIndex) {
    uint* args = (uint*)pc.cluster_args_bda;
    uint count = min(args[pc.in_args_word+3u],pc.max_out_nodes);
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    bool deep;
    uint slot = dagNodeSlot(count,cam.expansion_groups,groupID,ordinal,deep);
    if (slot>=count) return;
    if (deep && ordinal==0u) InterlockedAdd(args[CARGS_STAT_DOUBLE_GROUPS],1u);

    uint4 job = ((uint4*)pc.in_nodes_bda)[slot];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
    DagPart d;
    if (!openPart(cam,inst,pc.skin_mats_bda,job.z,(job.w & DAG_SIMPLE)!=0u,d)) return;
    bool main = pc.pass_mode==0u;
    DagHiZ hiz = {pc.hiz_bda,pc.hiz_width,pc.hiz_height,pc.hiz_footer_offset};
    uint outWord = main ? CARGS_CAND_PASS1 : CARGS_CAND_PASS2;
    GpuBvhNode parent = dagNode(d,job.y);
    bool first = deep ? ordinal==0u : ordinal%BVH_FANOUT==0u;
    // Deferred roots must be retested even when their entire cut fits at the root.
    if ((job.w & DAG_RETEST_INSTANCE)!=0u) {
        float4 bounds = nodeBounds(d,inst,pc.skin_mats_bda,parent);
        if (dagOccluded(cam,hiz,bounds,false)) return;
        if (first) InterlockedAdd(args[CARGS_STAT_INSTANCE_RECOVER],1u);
        if (rootCut(cam,d,parent)) {
            if (first) queueRoot(args,outWord,pc.out_candidates_bda,pc.max_candidates,job.x,job.z,d);
            return;
        }
    }
    uint index;
    GpuBvhNode node;
    if (!dagFrontier(d,job.y,parent,deep,cam.expansion_groups!=0u,ordinal,index,node)) return;
    uint simple = WaveActiveCountBits(d.simple);
    uint complex = WaveActiveCountBits(!d.simple);
    if (WaveIsFirstLane()) {
        InterlockedAdd(args[CARGS_STAT_BVH_NODES_VISITED],simple+complex);
        if (simple>0u) InterlockedAdd(args[CARGS_STAT_SIMPLE_NODES],simple);
        if (complex>0u) InterlockedAdd(args[CARGS_STAT_COMPLEX_NODES],complex);
    }
    // Leaf max_error/bounds are exactly its group parent error/LOD sphere.
    float2 scale = cameraScale(cam,d,node.lod_sphere);
    if (node.max_error*scale.x<=cam.cull_limits.x) return;
    float4 bounds = nodeBounds(d,inst,pc.skin_mats_bda,node);
    if (!sphereInView(cam,bounds)) return;
    if ((cam.culling_flags & DAG_CULL_NODE_HIZ)!=0u && (!main || historyValid(cam,inst))) {
        if (main && !d.simple) {
            DagPart old = d;
            GpuDrawInstance prior = inst;
            previousPart(cam,prior,pc.skin_mats_bda,job.z,old);
            bounds = nodeBounds(old,prior,pc.skin_mats_bda,node);
        }
        if (dagOccluded(cam,hiz,bounds,main)) {
            if (main) {
                // Queue the tested slice, never all of its siblings. A leaf is
                // represented as a one-child self visit by dagChild.
                queueNode(args,CARGS_BVH_RECOVERY_BASE,pc.deferred_nodes_bda,
                          uint4(job.x,index,job.z,job.w & DAG_SIMPLE),pc.max_out_nodes,cam.expansion_groups);
                uint n = WaveActiveCountBits(true);
                if (WaveIsFirstLane()) InterlockedAdd(args[CARGS_STAT_BVH_HIZ_CULLED],n);
            }
            return;
        }
    }
    if (bvhChildCount(node)!=0u) {
        if (pc.out_args_word!=0xffffffffu) {
            queueNode(args,pc.out_args_word,pc.out_nodes_bda,uint4(job.x,index,job.z,job.w & DAG_SIMPLE),
                      pc.max_out_nodes,cam.expansion_groups);
        } else { InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW],1u); }
        return;
    }
    GpuClusterGroup leaf;
    if (!residentGroup(d,node.first_child_or_group,leaf)) return;
    if (leaf.geometric_error*scale.y>cam.cull_limits.x && !hasStreamingFallback(cam,leaf)) return;
    queueRange(args,outWord,pc.out_candidates_bda,pc.max_candidates,job.x,job.z,
               leaf.resident_page_cluster,leaf.count_and_page & 0xffffu,d.simple ? DAG_PART_SIMPLE : 0u);
}
