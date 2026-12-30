import core.common;
#include "lighting/world_cache/world_lights.slang"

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
    bool dynamic=instHasPrevModel(inst) || inst.skin_offset!=0xffffffffu;
    int scale=dynamic?4:32;
    int3 q=int3(round(local*scale));
    local=float3(q)/scale;
    float reach=radius+min(step,max(0.5,radius));
    int3 lo=max(0,int3(floor((local-reach)/step)));
    int3 hi=min(WORLD_GRID-1,int3(floor((local+reach)/step)));
    if(any(lo>hi))return;
    int3 global=q+(cam.cacheAnchor-WORLD_GRID/2)*int(WORLD_LIGHT_CELL*scale);
    uint signature=inst.motion_key^(instMaterialIdx(inst)*0x85ebca6bu)^inst.tint_packed;
    signature^=asuint(global.x)*73856093u ^ asuint(global.y)*19349663u ^ asuint(global.z)*83492791u;
    // Rotation and scale matter even for a door turning around its center.
    uint3 axes=asuint(int3(round((inst.model_row0.xyz*7+inst.model_row1.xyz*13+
                                 inst.model_row2.xyz*31)*(dynamic?1:32))));
    uint hash=mixBits(signature ^ (axes.x+axes.y*67u+axes.z*743u) ^ 0xc6bc2796u);
    uint* grid=(uint*)cam.world_light_grid;
    // Eight signed corner writes describe the complete clipped box. A scan
    // along all three axes reconstructs its constant contribution even for a
    // building spanning thousands of cells. Arithmetic wraps modulo 2^32.
    // Coalesce identical-cell atomic writes across the wave (eliminates `(0,0,0)` L2 stall).
    [unroll]for(uint j=0;j<8;j++) {
        int3 corner=int3(j,j>>1,j>>2)&1;
        int3 c=lo+corner*(hi-lo+1);
        bool valid=all(c<WORLD_GRID);
        uint signedHash=(countbits(j)&1u)!=0u?0u-hash:hash;
        bool isOrigin=valid && !dynamic && (c.x==0 && c.y==0 && c.z==0);
        if(isOrigin) {
            uint waveSum=WaveActiveSum(signedHash);
            if(WaveIsFirstLane()) InterlockedAdd(grid[geometryIndex(int3(0,0,0))],waveSum);
        } else if(valid) {
            uint dstIdx=dynamic?dynamicIndex(c):geometryIndex(c);
            if(WaveActiveAllEqual(dstIdx)) {
                uint waveSum=WaveActiveSum(signedHash);
                if(WaveIsFirstLane()) InterlockedAdd(grid[dstIdx],waveSum);
            } else {
                InterlockedAdd(grid[dstIdx],signedHash);
            }
        }
    }
}

// Single-barrier subgroup inclusive prefix scan (works for Wave8/16/32/64; 1 barrier vs 7!).
groupshared uint2 waveTotals[8];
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
    uint2 v=valid?uint2(grid[geometryIndex(c)],grid[dynamicIndex(c)]):uint2(0,0);
    uint2 inclusive=WavePrefixSum(v)+v;
    uint waveSize=WaveGetLaneCount();
    uint waveIdx=lane/waveSize;
    uint waveLane=WaveGetLaneIndex();
    if(waveLane==waveSize-1u) waveTotals[waveIdx]=inclusive;
    GroupMemoryBarrierWithGroupSync();
    uint2 carry=0;
    for(uint w=0;w<waveIdx;++w) carry+=waveTotals[w];
    inclusive+=carry;
    if(valid) {
        if(axis==2)grid[influenceIndex(c)]+=inclusive.x;
        grid[geometryIndex(c)]=inclusive.x;
        grid[dynamicIndex(c)]=inclusive.y;
    }
}

// X-coalesced register column scan along Y (`[72, 1, 1]` groups of 32 contiguous X threads).
// Eliminates 192 B strided reads/writes and skips redundant stores when prefix carry is 0.
[shader("compute")]
[numthreads(32,1,1)]
void cs_scan_y(uint3 tid:SV_DispatchThreadID) {
    uint col = tid.x;
    uint totalCols = uint(WORLD_LIGHT_XZ * WORLD_LIGHT_XZ);
    if (col >= totalCols) return;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint* grid = (uint*)cam.world_light_grid;
    int x = int(col % uint(WORLD_LIGHT_XZ));
    int z = int(col / uint(WORLD_LIGHT_XZ));
    uint gBase = geometryIndex(int3(x, 0, z));
    uint dBase = dynamicIndex(int3(x, 0, z));
    uint accG = 0u;
    uint accD = 0u;
    [loop] for (uint y = 0u; y < uint(WORLD_LIGHT_Y); ++y) {
        uint off = y * uint(WORLD_LIGHT_XZ);
        uint prevG = accG;
        uint prevD = accD;
        accG += grid[gBase + off];
        accD += grid[dBase + off];
        if (prevG != 0u) grid[gBase + off] = accG;
        if (prevD != 0u) grid[dBase + off] = accD;
    }
}

// X-coalesced register column scan along Z (`[36, 1, 1]` groups of 32 contiguous X threads).
// Eliminates 4,608 B strided reads/writes, drops the dead `geometryIndex` write (only
// `influenceIndex` and `dynamicIndex` are read after Z), and skips zero RMWs.
[shader("compute")]
[numthreads(32,1,1)]
void cs_scan_z(uint3 tid:SV_DispatchThreadID) {
    uint col = tid.x;
    uint totalCols = uint(WORLD_LIGHT_XZ * WORLD_LIGHT_Y);
    if (col >= totalCols) return;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint* grid = (uint*)cam.world_light_grid;
    int x = int(col % uint(WORLD_LIGHT_XZ));
    int y = int(col / uint(WORLD_LIGHT_XZ));
    uint iBase = influenceIndex(int3(x, y, 0));
    uint gBase = geometryIndex(int3(x, y, 0));
    uint dBase = dynamicIndex(int3(x, y, 0));
    uint sliceStride = uint(WORLD_LIGHT_XZ * WORLD_LIGHT_Y);
    uint accG = 0u;
    uint accD = 0u;
    [loop] for (uint z = 0u; z < uint(WORLD_LIGHT_XZ); ++z) {
        uint off = z * sliceStride;
        uint prevD = accD;
        accG += grid[gBase + off];
        accD += grid[dBase + off];
        if (accG != 0u) grid[iBase + off] += accG;
        if (prevD != 0u) grid[dBase + off] = accD;
    }
}
