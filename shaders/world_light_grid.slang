import common;
#include "world_lights.slang"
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
    float reach=max(0.0,l.pos_and_range.w)+(kind==5u?0.5*l.shape_params.y:0);
    float3 origin=gridOrigin(cam);
    float3 p=l.pos_and_range.xyz-origin;
    int3 lo=clamp(int3(floor((p-reach)/float(WORLD_LIGHT_CELL))),0,WORLD_GRID-1);
    int3 hi=clamp(int3(floor((p+reach)/float(WORLD_LIGHT_CELL))),0,WORLD_GRID-1);
    uint3 dim=uint3(hi-lo+1);
    float power=dot(l.color_and_power.rgb,float3(0.2126,0.7152,0.0722))*l.color_and_power.w;
    if(power<=0) return;
    uint* grid=(uint*)cam.world_light_grid;
    for(uint i=lane;i<dim.x*dim.y*dim.z;i+=64){
        int3 c=lo+int3(i%dim.x,(i/dim.x)%dim.y,i/(dim.x*dim.y));
        float3 center=origin+(float3(c)+0.5)*float(WORLD_LIGHT_CELL);
        float3 d=localLightVector(l,kind,center);
        float dist=max(0.0,length(d)-0.866026*float(WORLD_LIGHT_CELL));
        if(dist>l.pos_and_range.w)continue;
        float estimate=power*lightRangeWindow(dist*dist,l.pos_and_range.w)/(1+dot(d,d));
        uint candidate=(asuint(estimate)&0xfffff000u)|(group.x+1u);
        uint slot=worldCellIndex(c);
        [unroll] for(uint k=0;k<WORLD_LIGHT_SLOTS;k++){
            uint prev;
            InterlockedMax(grid[slot+k],candidate,prev);
            candidate=min(candidate,prev);
            if(candidate==0)break;
        }
    }
}
