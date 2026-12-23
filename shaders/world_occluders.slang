import common;
#include "world_lights.slang"
#include "sampling/sequence.slang"

struct OccupancyPush { uint64_t camera, instances, count; };
[[vk::push_constant]] ConstantBuffer<OccupancyPush> pc;

// History depends on blockers as well as emitters. Rebuild the local
// signature from current GPU Scene instances. Removal changes the sum in
// exactly the cells previously touched, without a second scene snapshot.
[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 id:SV_DispatchThreadID) {
    uint dyn_count = uint(pc.count & 0xFFFFFFFFull);
    uint static_low = uint(pc.count >> 32u);
    uint total = dyn_count + (GPU_MAX_INSTANCES - static_low);
    if(id.x>=total)return;
    uint i = (id.x < dyn_count) ? id.x : (static_low + (id.x - dyn_count));
    GpuCamera cam=*(GpuCamera*)pc.camera;
    GpuDrawInstance inst=((GpuDrawInstance*)pc.instances)[i];
    float radius=inst.bounds_sphere.w;
    if(radius<=0)return;
    float step=float(WORLD_LIGHT_CELL);
    float3 local=inst.bounds_sphere.xyz-(cam.scene_origin_delta.xyz+gridOrigin(cam));
    // Quantize relative to a world-aligned origin. Do not include draw slot,
    // previous model offset, bone upload address or projected coverage.
    bool dynamic=inst.prev_model_idx!=0xffffffffu || inst.skin_offset!=0xffffffffu;
    int scale=dynamic?4:32;
    int3 q=int3(round(local*scale));
    local=float3(q)/scale;
    float reach=radius+min(step,max(0.5,radius));
    int3 lo=max(0,int3(floor((local-reach)/step)));
    int3 hi=min(WORLD_GRID-1,int3(floor((local+reach)/step)));
    if(any(lo>hi))return;
    int3 global=q+(cam.cacheAnchor-WORLD_GRID/2)*int(WORLD_LIGHT_CELL*scale);
    uint signature=inst.motion_key^(inst.material_idx*0x85ebca6bu)^inst.tint_packed;
    signature^=asuint(global.x)*73856093u ^ asuint(global.y)*19349663u ^ asuint(global.z)*83492791u;
    // Rotation and scale matter even for a door turning around its center.
    uint3 axes=asuint(int3(round((inst.model_row0.xyz*7+inst.model_row1.xyz*13+
                                 inst.model_row2.xyz*31)*(dynamic?1:32))));
    uint hash=mixBits(signature ^ (axes.x+axes.y*67u+axes.z*743u) ^ 0xc6bc2796u);
    uint* grid=(uint*)cam.world_light_grid;
    // Eight signed corner writes describe the complete clipped box. A scan
    // along all three axes reconstructs its constant contribution even for a
    // building spanning thousands of cells. Arithmetic wraps modulo 2^32.
    [unroll]for(uint j=0;j<8;j++) {
        int3 corner=int3(j,j>>1,j>>2)&1;
        int3 c=lo+corner*(hi-lo+1);
        if(any(c>=WORLD_GRID))continue;
        uint signedHash=(countbits(j)&1u)!=0u?0u-hash:hash;
        InterlockedAdd(grid[dynamic?dynamicIndex(c):geometryIndex(c)],signedHash);
    }
}

// Inclusive scans fit one world row into one group. Ping-pong LDS avoids
// relying on either a particular subgroup width or lane mapping.
groupshared uint2 row[2][64];
[shader("compute")]
[numthreads(64,1,1)]
void cs_scan(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint* grid=(uint*)cam.world_light_grid;
    uint axis=uint(pc.count);
    int3 c;
    c[axis]=int(lane);
    c[(axis+1u)%3u]=int(group.x);
    c[(axis+2u)%3u]=int(group.y);
    bool valid=lane<uint(WORLD_GRID[axis]);
    uint2 v=0;
    if(valid)v=uint2(grid[geometryIndex(c)],grid[dynamicIndex(c)]);
    row[0][lane]=v;
    GroupMemoryBarrierWithGroupSync();
    [unroll]for(uint i=0;i<6;i++) {
        uint offset=1u<<i;
        if(lane>=offset)v+=row[i&1u][lane-offset];
        row[(i+1u)&1u][lane]=v;
        GroupMemoryBarrierWithGroupSync();
    }
    if(valid) {
        if(axis==2)grid[influenceIndex(c)]+=v.x;
        grid[geometryIndex(c)]=v.x;
        grid[dynamicIndex(c)]=v.y;
    }
}
