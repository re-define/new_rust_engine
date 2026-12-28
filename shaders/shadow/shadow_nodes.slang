// Reuse the camera's traversal buffers after the final Hi-Z build. The mask
// travels with each job so clipmaps never consume one another's LOD decisions.
import core.common;
import geometry.ndag;
import shadow.shadow_views;

struct ShadowWalkPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t frame_bda;
    uint64_t mapping_bda;
    uint64_t wanted_bda;
    uint64_t args_bda;
    uint64_t input_bda;
    uint64_t output_bda;
    uint64_t ranges_bda;
    uint instance_count;
    uint max_nodes;
    uint max_ranges;
    uint in_word;
    uint out_word;
    uint padding;
};
[[vk::push_constant]] ConstantBuffer<ShadowWalkPush> pc;

[shader("compute")]
[numthreads(64,1,1)]
void cs_seed(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.instance_count) return;
    uint idx = ((uint*)pc.input_bda)[tid.x];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    uint64_t* masks = (uint64_t*)(pc.mapping_bda + uint64_t(VSM_TOTAL_PAGES * 4u));
    uint views = casterViews(masks,inst,3u);
    if (views==0u) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.frame_bda;
    uint* args = (uint*)pc.args_bda;
    uint asm_cnt = instAssemblyCount(inst);
    uint asm_off = instAssemblyOffset(inst);
    for (uint part=0u; part<max(1u,asm_cnt); ++part) {
        uint slot = asm_cnt==0u ? ASSEMBLY_PART_NONE : asm_off+part;
        DagPart d;
        if (!openPart(cam,inst,pc.skin_mats_bda,slot,simpleInstance(inst,slot),d)) continue;
        GpuBvhNode root = dagNode(d,0u);
        float4 b = nodeBounds(d,inst,pc.skin_mats_bda,root);
        uint active = visibleViews(cam,f,masks,pc.wanted_bda,b,views,root.max_error*d.lodScale,true);
        if (active==0u) continue;
        uint flags = (active<<16u) | (d.simple ? DAG_PART_SIMPLE : 0u);
        queueNode(args,pc.out_word,pc.output_bda,uint4(idx,0u,slot,flags),pc.max_nodes,cam.expansion_groups);
    }
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_nodes(uint3 groupID : SV_GroupID, uint ordinal : SV_GroupIndex) {
    uint* args = (uint*)pc.args_bda;
    uint count = min(args[pc.in_word+3u],pc.max_nodes);
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    bool deep;
    uint slot = dagNodeSlot(count,cam.expansion_groups,groupID,ordinal,deep);
    if (slot>=count) return;
    uint4 job = ((uint4*)pc.input_bda)[slot];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
    DagPart d;
    if (!openPart(cam,inst,pc.skin_mats_bda,job.z,(job.w & DAG_PART_SIMPLE)!=0u,d)) return;
    uint index;
    GpuBvhNode node;
    if (!dagFrontier(d,job.y,dagNode(d,job.y),deep,cam.expansion_groups!=0u,ordinal,index,node)) return;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.frame_bda;
    uint64_t* masks = (uint64_t*)(pc.mapping_bda + uint64_t(VSM_TOTAL_PAGES * 4u));
    float4 b = nodeBounds(d,inst,pc.skin_mats_bda,node);
    uint active = visibleViews(cam,f,masks,pc.wanted_bda,b,job.w>>16u,node.max_error*d.lodScale,false);
    if (active==0u) return;
    uint sharedCount = WaveActiveCountBits(countbits(active)>1u);
    if (WaveIsFirstLane() && sharedCount!=0u) InterlockedAdd(args[CARGS_STAT_SHADOW_SHARED],sharedCount);
    uint flags = (active<<16u) | (job.w & DAG_PART_SIMPLE);
    if (bvhChildCount(node)!=0u) {
        if (pc.out_word!=0xffffffffu) {
            queueNode(args,pc.out_word,pc.output_bda,uint4(job.x,index,job.z,flags),pc.max_nodes,cam.expansion_groups);
        } else InterlockedAdd(args[CARGS_STAT_SHADOW_SPILL],1u);
        return;
    }
    GpuClusterGroup group;
    if (!residentGroup(d,node.first_child_or_group,group)) return;
    if (group.geometric_error>0.0) {
        uint tooCoarse = 0u;
        for (uint bits=active; bits!=0u; bits&=bits-1u) {
            uint level = firstbitlow(bits);
            if (group.geometric_error*d.lodScale > shadowThreshold(cam,f,level))
                tooCoarse |= 1u<<level;
        }
        if (tooCoarse!=0u && !hasStreamingFallback(cam,group)) {
            active &= ~tooCoarse;
            if (active==0u) return;
            flags = (active<<16u) | (job.w & DAG_PART_SIMPLE);
        }
    }
    queueRange(args,CARGS_DAG_SHADOW_RANGES,pc.ranges_bda,pc.max_ranges,job.x,job.z,
               group.resident_page_cluster,group.count_and_page & 0xffffu,flags);
}
