import core.common;
#include "sampling/sequence.slang"
#include "raytracing/surface_trace.slang"

struct ParticlePush {
    uint64_t camera, vis, points, energy;
    uint point_count, grid_side, mode, hdr;
};
struct Point {
    float3 world;
    uint seed;
};
[[vk::push_constant]] ConstantBuffer<ParticlePush> pc;

float3 random3(uint s) {
    return float3(unitSample(s), unitSample(s^0x457284afu), unitSample(s^0x107b4235u));
}

// Recenter the active volume on cell boundaries. Positions in overlapping
// cells depend only on signed world coordinates, never the camera or frame.
[shader("compute")]
[numthreads(64,1,1)]
void cs_points(uint3 id:SV_DispatchThreadID) {
    if (id.x >= pc.point_count) return;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint n = pc.grid_side;
    int3 local = int3(id.x%n, (id.x/n)%n, id.x/(n*n)) - int(n/2);
    int3 cell = int3(floor(cam.camera_world_pos.xyz/4.0)) + local;
    Point point;
    point.seed = mixBits(asuint(cell.x)*73856093u ^ asuint(cell.y)*19349663u ^ asuint(cell.z)*83492791u ^ 0x17beef28u);
    float3 jitter = pc.mode == 0 ? random3(point.seed)*0.8 + 0.1 : float3(0.5);
    point.world = (float3(cell)+jitter) * 4.0;
    ((Point*)pc.points)[id.x] = point;
}

// One workgroup per emitter. Analytic trajectories allow cell entry, camera
// cuts and arbitrary capture times without a warm-up simulation.
[shader("compute")]
[numthreads(32,1,1)]
void cs_splat(uint3 group:SV_GroupID, uint lane:SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    bool snow = pc.mode != 0;
    Point point;
    point.world = floor(cam.camera_world_pos.xyz/8.0)*8.0 + 4;
    point.seed = 1729;
    if (pc.points != 0) {
        point = ((Point*)pc.points)[group.x];
        if (!snow && (lane >= 3 || unitSample(point.seed^0x48c53abu) < 0.65)) return;
    }
    uint seed = mixBits(point.seed + lane*0x9e3779b9u);
    float3 r = random3(seed);
    float t = cam.camera_world_pos.w;
    float age = frac(t*(snow ? 0.31 : 0.12) + r.z);
    float phase = t*(0.6+r.x) + r.y*6.2831853;
    float3 pos = point.world - cam.camera_world_pos.xyz;
    if (snow) {
        pos += float3((r.x-0.5)*4 + 0.6*age + 0.2*sin(phase), (0.5-age)*4, (r.y-0.5)*4);
    } else {
        pos += float3(cos(phase), sin(phase*1.6)*0.5 + 1.2*(age-0.5), sin(phase)) * (0.4+r.x);
    }
    if (pc.points == 0) pos += (random3(seed^0xab245623u)-0.5)*14;
    float dist = length(pos);
    uint2 center;
    if (dist < 0.3 || dist > 23 || !projectPixel(cam,pos,center)) return;
    float life = saturate(min(age,1-age)*8) * (1-smoothstep(14,23,dist)) * smoothstep(0.3,1,dist);
    float intensity = life * (snow ? 0.38 : 1.2+0.75*sin(phase*2));
    uint2 size = cam.screen_and_counts.xy;
    float4 clip = mul(cam.view_proj, float4(pos, 1.0));
    if (clip.w <= 1e-4) return;
    float part_rev_z = clip.z / clip.w;
    float radius = clamp(size.y*(snow ? 0.008 : 0.016)/dist,0.8,2.5);
    // Fixed-point addition is order independent even for overlapping sprites.
    for (int y=-2; y<=2; ++y) for (int x=-2; x<=2; ++x) {
        int2 px = int2(center)+int2(x,y);
        if (any(px < 0) || any(px >= int2(size))) continue;
        uint64_t v = ((uint64_t*)pc.vis)[px.y*size.x+px.x];
        if (v != 0ull && asfloat(uint(v >> 32ull)) > part_rev_z) continue;
        float weight = exp(-2.0*float(x*x+y*y)/(radius*radius));
        uint amount = uint(intensity*weight*1024);
        if (amount != 0) InterlockedAdd(((uint*)pc.energy)[px.y*size.x+px.x],amount);
    }
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 size = cam.screen_and_counts.xy;
    if (any(id.xy >= size)) return;
    uint amount = ((uint*)pc.energy)[id.y*size.x+id.x];
    if (amount == 0) return;
    float3 tint = pc.mode == 0 ? float3(1,0.82,0.28) : float3(0.78,0.88,1);
    float4 hdr = gStorageImages[pc.hdr][id.xy];
    hdr.rgb += tint * min(amount*(1.0/1024.0),6.0);
    gStorageImages[pc.hdr][id.xy] = hdr;
}
