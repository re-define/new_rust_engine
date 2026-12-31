import core.common;
#include "lighting/world_cache/world_lights.slang"
#include "lighting/radiance/probe_volume.slang"
#include "lighting/radiance/radiance_push.slang"

// While this pass runs, every scheduled probe exposes its raw measurement via
// `rcRaw(pending - 1)` while non-scheduled neighbors expose their persistent page.
// Each scheduled job writes exclusively to its own `cell.page`, so filtering and
// publication execute in-place with zero intermediate `RadiancePublish` copy!
struct FilterNeighbor {
    uint64_t rays;
    float3 delta;
    uint refined;
};
groupshared FilterNeighbor neighbors[6];
groupshared uint localDepth[RC_RAYS];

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
    // Scheduled neighbors publish ready concurrently. Their coordinates and
    // page IDs stay fixed from compact through filter, even on a cold start.
    uint page=0;
    [branch] if(pending==0) {
        page=rcReady(pc.data)[slot];
        if(page==0)return n;
    }
    if(any(rcCells(pc.data)[slot].cell!=coord))return n;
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
bool rcBlockedKey(uint depthKey,float3 point) {
    float d=rcDepth(RcRay(0,0,depthKey));
    return depthKey==65535u || (d>0 && d*d<dot(point,point));
}
bool rcBlockedLocal(float3 point) {
    return rcBlockedKey(localDepth[rcLayout.directionIndex(point)],point);
}
float neighborWeight(float3 d,float3 toHit) {
    float cosine=dot(toHit,d)*rsqrt(max(dot(toHit,toHit),1.e-8));
    // Chord length is a stable small-angle approximation in the 0.2 rad cone.
    return saturate(1.0-sqrt(max(0.0,2-2*cosine))/0.19966683);
}
void spatialFilterDirection(GpuCamera cam,float3 center,RcRay current,float3 d,
                            out float3 outBounce,out float3 outSky) {
    float3 sum=unpackRadiance(current.bounce);
    float3 sky=unpackRadiance(current.sky);
    if(current.depthKey==0 || current.depthKey==65535u || rcBack(current)) {
        outBounce=sum;
        outSky=sky;
        return;
    }
    float3 hit=d*rcDepth(current);
    float total=1;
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
        if(w<=0)continue;
        // Test visibility strictly in front of the actual hit endpoints; `toHit*0.92` shares
        // exact direction with `toHit`, so `other.depthKey` is already fetched for `otherRay`!
        if(rcBlockedLocal(predicted*0.92) || rcBlockedKey(other.depthKey,toHit*0.92))continue;
        if(rcLightTag(cam,center+predicted)!=(other.depthKey>>16))continue;
        sum+=unpackRadiance(other.bounce)*w;
        sky+=unpackRadiance(other.sky)*w;
        total+=w;
    }
    outBounce=sum/total;
    outSky=sky/total;
}
RcRay blendTemporal(RcCell cell,uint level,RcPage* tile,uint ray,RcRay current,
                    float3 sum,float3 sky) {
    if(current.depthKey==0 || current.depthKey==65535u || rcBack(current))return current;
    if(cell.updates!=0) {
        RcRay old=tile->rays[ray];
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

#ifdef IRRADIANCE_FIELD
static const uint RC_FILTER_THREADS = 64u;
#else
static const uint RC_FILTER_THREADS = 128u;
#endif

[shader("compute")]
[numthreads(RC_FILTER_THREADS,1,1)]
void cs_filter(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    uint job=group.x;
    uint slot=rcJobSlot(job);
    uint level=slot/RC_CELLS;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    RcCell cell=rcCells(pc.data)[slot];
    RcPage* tile=rcPage(pc.data,cell.page);
    RcRay* raw=rcRaw(job);
    uint mask=rcJobMask(job);

    if(lane<6)neighbors[lane]=loadNeighbor(cell,level,lane);
    [loop]for(uint r=lane;r<RC_RAYS;r+=RC_FILTER_THREADS) localDepth[r]=raw[r].depthKey;
    GroupMemoryBarrierWithGroupSync();

    // Unrefined coarse parent tiles share one direction and one raw measurement
    // across all 4 children -> run the 6-neighbor spatial filter ONCE (4x speedup)!
    // Iterate in 8x8 parent-tile-major order so `(mask & tileBit)` is 100% warp-uniform!
    float3 center = rcLocation(cam, cell.cell, level) + rcOffset(pc.data, cell.page);
    uint prevRefined = tile->refined;
    uint baseSide = rcLayout.baseSide;
    [loop]for(uint iter=lane;iter<RC_BASE;iter+=RC_FILTER_THREADS) {
        uint tileIdx = iter >> 6u;
        uint inTile = iter & 63u;
        uint2 tileXY = uint2(tileIdx % RC_TILE_SIDE, tileIdx / RC_TILE_SIDE) * RC_TILE
                     + uint2(inTile & 7u, inTile >> 3u);
        uint baseRay = tileXY.x + tileXY.y * baseSide;
        uint c0=rcLayout.child(baseRay,0);
        uint tileBit=1u<<tileIdx;
        if((mask&tileBit)==0) {
            RcRay current=raw[c0];
            float3 sum,sky;
            spatialFilterDirection(cam,center,current,rcLayout.baseDirection(baseRay),sum,sky);
            bool prevCoarse=(cell.updates==0 || (prevRefined&tileBit)==0);
            if(prevCoarse) {
                RcRay filtered=blendTemporal(cell,level,tile,c0,current,sum,sky);
                tile->rays[c0]=filtered;
                tile->rays[rcLayout.child(baseRay,1)]=filtered;
                tile->rays[rcLayout.child(baseRay,2)]=filtered;
                tile->rays[rcLayout.child(baseRay,3)]=filtered;
            } else {
                [unroll]for(uint k=0;k<4;k++) {
                    uint c=rcLayout.child(baseRay,k);
                    tile->rays[c]=blendTemporal(cell,level,tile,c,current,sum,sky);
                }
            }
        } else {
            [unroll]for(uint k=0;k<4;k++) {
                uint c=rcLayout.child(baseRay,k);
                RcRay current=raw[c];
                float3 sum,sky;
                spatialFilterDirection(cam,center,current,rcLayout.direction(c),sum,sky);
                tile->rays[c]=blendTemporal(cell,level,tile,c,current,sum,sky);
            }
        }
    }
    // Finish all reads of this page's old refinement mask and update count
    // before lane zero replaces them in device memory.
    DeviceMemoryBarrierWithGroupSync();
    if(lane==0) {
        tile->refined=mask;
        // Other groups may still read this cell's coordinates and page.
        rcCells(pc.data)[slot].frame=cam.screen_and_counts.w;
        rcCells(pc.data)[slot].updates=min(cell.updates,0xfffffffeu)+1u;
        rcReady(pc.data)[slot]=cell.page;
    }
}
