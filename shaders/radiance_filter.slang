import common;
#include "sampling/sequence.slang"
#include "world_lights.slang"
#include "probe_volume.slang"
#include "radiance_push.slang"

// While this pass runs the atlas is read-only. A scheduled neighbor
// exposes its raw measurement. Other neighbors expose the last publication.
struct FilterNeighbor {
    uint64_t rays;
    float3 delta;
    uint refined;
};
groupshared FilterNeighbor neighbors[6];
int3 axisOffset(uint i) {
    int3 offset=0;
    offset[i/2]=(i&1u)!=0?1:-1;
    return offset;
}
FilterNeighbor loadNeighbor(RcCell cell,uint level,uint i) {
    FilterNeighbor n=(FilterNeighbor)0;
    int3 offset=axisOffset(i);
    int3 coord=cell.cell+offset;
    uint slot=rcIndex(coord,level);
    uint pending=rcDemand()[slot];
    uint page=rcReady(pc.data)[slot];
    if((page|pending)==0 || any(rcCells(pc.data)[slot].cell!=coord))return n;
    n.delta=float3(offset)*rcStep(level)+rcOffset(pc.data,rcCells(pc.data)[slot].page)-rcOffset(pc.data,cell.page);
    if(pending!=0) {
        n.rays=uint64_t(rcRaw(pending-1u));
        n.refined=rcJobMask(pending-1u);
    } else {
        RcPage* tile=rcPage(pc.data,page);
        n.rays=uint64_t(&tile->rays[0]);
        n.refined=tile->refined;
    }
    return n;
}
bool rcBlocked(RcRay* rays,float3 point) {
    uint ray=rcLayout.directionIndex(point);
    RcRay sample=rays[ray];
    float d=rcDepth(sample);
    return sample.depthKey==65535u || (d>0 && d*d<dot(point,point));
}
float neighborWeight(float3 d,float3 toHit) {
    float cosine=dot(toHit,d)*rsqrt(max(dot(toHit,toHit),1.e-8));
    // Chord length is a stable small-angle approximation in the 0.2 rad cone.
    return saturate(1.0-sqrt(max(0.0,2-2*cosine))/0.19966683);
}
RcRay filterDirection(GpuCamera cam,RcCell cell,uint level,uint job,uint ray) {
    RcRay* raw=rcRaw(job);
    RcRay current=raw[ray];
    if(current.depthKey==0 || current.depthKey==65535u || rcBack(current))return current;
    float3 d=rcDirection(rcJobMask(job),ray);
    float3 hit=d*rcDepth(current);
    float3 center=rcLocation(cam,cell.cell,level)+rcOffset(pc.data,cell.page);
    float3 sum=unpackRadiance(current.bounce);
    float3 sky=unpackRadiance(current.sky);
    float total=1;
    float offset=2*max(rcStep(level),rcMinimum(level));
    [loop]for(uint i=0;i<6;i++) {
        FilterNeighbor n=neighbors[i];
        if(n.rays==0)continue;
        RcRay* rays=(RcRay*)n.rays;
        float3 toHit=hit-n.delta;
        uint otherRay=rcLayout.directionIndex(toHit);
        RcRay other=rays[otherRay];
        if(other.depthKey==0 || other.depthKey==65535u || rcBack(other))continue;
        float3 nd=rcDirection(n.refined,otherRay);
        float3 predicted=n.delta+nd*rcDepth(other);
        float w=neighborWeight(d,predicted);
        if(w<=0 || rcLightTag(cam,center+predicted)!=(other.depthKey>>16))continue;
        if(rcBlocked(raw,n.delta+offset*nd) || rcBlocked(rays,offset*d-n.delta))continue;
        sum+=unpackRadiance(other.bounce)*w;
        sky+=unpackRadiance(other.sky)*w;
        total+=w;
    }
    sum/=total;
    sky/=total;
    if(cell.updates!=0) {
        RcRay old=rcPage(pc.data,cell.page)->rays[ray];
        if(old.depthKey!=0 && old.depthKey!=65535u && !rcBack(old) &&
           (old.depthKey>>16)==(current.depthKey>>16) &&
           abs(rcDepth(old)-rcDepth(current))<0.12*rcStep(level)) {
            sum=lerp(unpackRadiance(old.bounce),sum,0.25);
            sky=lerp(unpackRadiance(old.sky),sky,0.25);
        }
    }
    current.bounce=packRadiance(sum);
    current.sky=packRadiance(sky);
    return current;
}
[shader("compute")]
[numthreads(128,1,1)]
void cs_filter(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint job=group.x;
    uint slot=rcJobSlot(job);
    uint level=slot/RC_CELLS;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    RcCell cell=rcCells(pc.data)[slot];
    if(lane<6)neighbors[lane]=loadNeighbor(cell,level,lane);
    GroupMemoryBarrierWithGroupSync();
    [loop]for(uint ray=lane;ray<RC_RAYS;ray+=128)
        rcFiltered(job)[ray]=filterDirection(cam,cell,level,job,ray);
}

[shader("compute")]
[numthreads(128,1,1)]
void cs_publish(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint job=group.x;
    uint slot=rcJobSlot(job);
    RcCell cell=rcCells(pc.data)[slot];
    RcPage* tile=rcPage(pc.data,cell.page);
    [loop]for(uint ray=lane;ray<RC_RAYS;ray+=128)tile->rays[ray]=rcFiltered(job)[ray];
    if(lane==0) {
        tile->refined=rcJobMask(job);
        cell.frame=(*(GpuCamera*)pc.camera).screen_and_counts.w;
        cell.updates=min(cell.updates,0xfffffffeu)+1u;
        rcCells(pc.data)[slot]=cell;
        rcReady(pc.data)[slot]=cell.page;
    }
}
