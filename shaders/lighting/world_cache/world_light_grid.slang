import core.common;
#include "lighting/world_cache/world_lights.slang"
#include "sampling/sequence.slang"

uint lightingRevision(GpuCamera cam,GpuLight l) {
    int3 q=int3(round((l.pos_and_range.xyz+cam.cacheFraction)*32.0))
         + cam.cacheAnchor*int(WORLD_LIGHT_CELL*32);
    uint hash=asuint(q.x)*19u+asuint(q.y)*193u+asuint(q.z)*9203u;
    uint4 a=asuint(l.color_and_power),b=asuint(l.shape_params),d=asuint(l.dir_and_type);
    hash=mixBits(hash ^ a.x ^ (a.y*71u) ^ (a.z*299u) ^ (a.w*419u) ^ asuint(l.pos_and_range.w));
    return mixBits(hash ^ b.x ^ b.y*11u ^ b.z*137u ^ uint(l.shape_params.w) ^
                   d.x*431u ^ d.y*17u ^ d.z*73u ^ d.w);
}
struct GridPush { uint64_t camera, count; };
[[vk::push_constant]] ConstantBuffer<GridPush> pc;

// One group per lamp, bounded top-K insertion. Forward the smaller value so
// the sorted set is independent of the order in which workgroups arrive.
[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    if(group.x>=pc.count)return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    GpuLight l=((GpuLight*)cam.world_lights)[group.x];
    uint kind=uint(l.dir_and_type.w+0.5);
    // Two cells around each lamp cover nearby bounce receivers, without
    // invalidating a distant part of the city when this fixture switches off.
    float bounceRadius=2.0*float(WORLD_LIGHT_CELL);
    uint revision=lightingRevision(cam,l);
    float reach=bounceRadius+max(0.0,l.pos_and_range.w)+(kind==5u?0.5*l.shape_params.y:0);
    float3 origin=gridOrigin(cam);
    float3 p=l.pos_and_range.xyz-origin;
    int3 lo=clamp(int3(floor((p-reach)/float(WORLD_LIGHT_CELL))),0,WORLD_GRID-1);
    int3 hi=clamp(int3(floor((p+reach)/float(WORLD_LIGHT_CELL))),0,WORLD_GRID-1);
    uint3 dim=uint3(hi-lo+1);
    float power=dot(l.color_and_power.rgb,float3(0.2126,0.7152,0.0722))*l.color_and_power.w;
    if(power<=0) return;
    uint* grid=(uint*)cam.world_light_grid;
    bool movable=lightIsMovable(l);
    // Movable lamps (e.g. vehicle headlights) write 8-corner signed deltas into
    // `dynamicIndex` (prefix-summed by `WorldOccluders` scan) instead of `influenceIndex`
    // (`.structural`), so passing traffic never wipes static GI / Direct / Cache histories.
    if(movable && lane<8u) {
        int3 dLo=max(0,int3(floor((p-reach)/float(WORLD_LIGHT_CELL))));
        int3 dHi=min(WORLD_GRID-1,int3(floor((p+reach)/float(WORLD_LIGHT_CELL))));
        if(all(dLo<=dHi)) {
            int3 corner=int3(lane,lane>>1,lane>>2)&1;
            int3 c=dLo+corner*(dHi-dLo+1);
            if(all(c<WORLD_GRID)) {
                uint signedHash=(countbits(lane)&1u)!=0u?(0u-revision):revision;
                InterlockedAdd(grid[dynamicIndex(c)],signedHash);
            }
        }
    }
    for(uint i=lane;i<dim.x*dim.y*dim.z;i+=64){
        int3 c=lo+int3(i%dim.x,(i/dim.x)%dim.y,i/(dim.x*dim.y));
        float3 center=origin+(float3(c)+0.5)*float(WORLD_LIGHT_CELL);
        float3 d=localLightVector(l,kind,center);
        float dist=max(0.0,length(d)-0.866026*float(WORLD_LIGHT_CELL));
        if(dist>l.pos_and_range.w+bounceRadius)continue;
        // Commutative addition retains even multiplicities of identical static lights.
        if(!movable)InterlockedAdd(grid[influenceIndex(c)],revision);
        if(dist>l.pos_and_range.w)continue;
        float estimate=power*lightRangeWindow(dist*dist,l.pos_and_range.w)/(1+dot(d,d));
        uint candidate=(asuint(estimate)&0xfffff000u)|(group.x+1u);
        uint slot=worldCellIndex(c);
        [unroll] for(uint k=0;k<WORLD_LIGHT_ANCHORS;k++){
            uint prev;
            InterlockedMax(grid[slot+k],candidate,prev);
            candidate=min(candidate,prev);
            if(candidate==0)break;
        }
        // Every item displaced from the sorted prefix falls through once.
        // Random priorities, independent of power, give a uniform subset of
        // the remainder. A lamp still receives only one slot in the cell.
        if(candidate!=0){
            uint overflow=candidate&4095u;
            uint key=lightKey(((GpuLight*)cam.world_lights)[overflow-1]);
            int3 world=c+cam.cacheAnchor-WORLD_GRID/2;
            uint salt=asuint(world.x)*73856093u ^ asuint(world.y)*19349663u ^ asuint(world.z)*83492791u;
            uint priority=mixBits(key^mixBits(salt^cam.screen_and_counts.w));
            uint sample=(priority&0xfffff000u)|overflow;
            InterlockedAdd(grid[slot+WORLD_LIGHT_STRIDE-1u],1u);
            [unroll] for(uint j=0;j<WORLD_LIGHT_TAIL;j++){
                uint prev;
                InterlockedMax(grid[slot+WORLD_LIGHT_ANCHORS+j],sample,prev);
                sample=min(sample,prev);
                if(sample==0)break;
            }
        }
    }
}
