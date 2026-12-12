// Screen probes and two world-space radiance caches. Level 0 stores direct
// plus another diffuse bounce. Level 1 stores direct illumination only.
import common;
#include "light_sampling.slang"
#include "surface_trace.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#endif

struct GiPush {
    uint64_t camera, vis, tlas, probes, last_probes, previous, current, lights;
    uint direct, indirect, normal, albedo, cells, history;
};
[[vk::push_constant]] ConstantBuffer<GiPush> pc;

struct Probe {
    float4 position, normal, radiance;
};
struct Surface {
    float3 p, n, diffuse;
};

bool loadSurface(GpuCamera cam, uint2 px, out Surface s) {
    s = (Surface)0;
    if (!reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,s.p)) return false;
    float rough, alpha, metal;
    bool foliage;
    if (!unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),s.n,rough,foliage,alpha)) return false;
    uint shading;
    float3 color;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px,0)),color,shading,metal);
    if (shading != SHADING_EMITTER) s.diffuse = saturate(color) * (1-metal);
    return true;
}

float3 cosineDirection(float3 n, uint seed) {
    float3 disk = sampleDisk(n,seed);
    return disk + n * sqrt(saturate(1-dot(disk,disk)));
}

bool bounce(GpuCamera cam, Surface from, float3 dir, out Surface s, out float3 direct) {
    s = (Surface)0;
    direct = 0;
    float3 origin = offsetSurface(from.p,from.n,dir);
    float3 p;
#ifdef USE_RAY_QUERY
    RayDesc ray = {origin,0.008,dir,60.0};
    RayQuery<RAY_FLAG_FORCE_OPAQUE> query;
    query.TraceRayInline(rayScene(pc.tlas),0,255,ray);
    while (query.Proceed()) {}
    if (query.CommittedStatus() != COMMITTED_TRIANGLE_HIT) return false;
    p = origin + dir * query.CommittedRayT();
#else
    if (!traceDepth(cam,pc.vis,origin,dir,4.8,16,p)) return false;
#endif
    uint2 px;
    if (projectPixel(cam,p,px) && loadSurface(cam,px,s)
        && length(s.p-p) < max(0.12, length(p)*0.012)) {
        direct = gTextures[pc.direct].Load(int3(px,0)).rgb;
        return true;
    }
#ifdef USE_RAY_QUERY
    // Hidden surfaces have no raster material. Approximate with a diffuse
    // reflector facing the incident ray, shadowed by the primary light.
    s.p = p;
    s.n = -dir;
    s.diffuse = float3(0.35);
    if (cam.primary_shadow_light_idx < cam.screen_and_counts.z) {
        GpuLight l = ((GpuLight*)pc.lights)[cam.primary_shadow_light_idx];
        float3 sun = -normalize(l.dir_and_type.xyz);
        float cosine = saturate(dot(s.n,sun));
        if (cosine > 0 && !occluded(pc.tlas, offsetSurface(p,s.n,sun),sun,10000.0))
            direct = s.diffuse * (cosine / 3.14159265) * l.color_and_power.rgb * l.color_and_power.w;
    }
    return true;
#else
    return false;
#endif
}

uint cellKey(GpuCamera cam, Surface s, uint level) {
    int3 cell = int3(floor((cam.camera_world_pos.xyz + s.p) * (level == 0 ? 2.0 : 1.0)));
    uint3 n = uint3(round((s.n + 1) * 1.5));
    uint normal = n.x | (n.y << 2) | (n.z << 4);
    return mixBits(mixBits(asuint(cell.x)) ^ asuint(cell.y)*73856093u ^
                   asuint(cell.z)*19349663u ^ normal*83492791u) | 0x80000000u;
}

bool historyValid(GpuCamera cam) {
    return pc.history != 0 && (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) == 0 &&
        ((uint*)pc.previous)[pc.cells*8] + 1u == cam.screen_and_counts.w;
}

float3 cache(GpuCamera cam, Surface s, uint level, float3 color) {
    uint key = cellKey(cam,s,level);
    uint offset = (pc.cells * level + (key & (pc.cells-1))) * 4;
    uint* prev = (uint*)pc.previous;
    uint* dst = (uint*)pc.current;
    float3 result = clamp(color,0.0,32.0);
    if (historyValid(cam) && prev[offset] == key) {
        float3 old = asfloat(uint3(prev[offset+1],prev[offset+2],prev[offset+3]));
        result = lerp(old,result,0.22);
    }
    // One writer per cell. Current values are consumed only next frame.
    uint original;
    InterlockedCompareExchange(dst[offset],0u,key,original);
    if (original == 0) {
        dst[offset+1] = asuint(result.x);
        dst[offset+2] = asuint(result.y);
        dst[offset+3] = asuint(result.z);
    }
    return result;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_trace(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 extent = cam.screen_and_counts.xy;
    uint2 grid = (extent+7)/8;
    if (any(id.xy >= grid)) return;
    uint index = id.y * grid.x + id.x;
    if (index == 0) ((uint*)pc.current)[pc.cells*8] = cam.screen_and_counts.w;
    uint seed = mixBits(index) ^ cam.screen_and_counts.w;
    Probe probe = (Probe)0;
    Surface src;
    uint2 center = min(id.xy*8+4,extent-1);
    if (loadSurface(cam,center,src)) {
        float3 sum = 0;
        [loop] for (uint i=0; i<4; ++i) {
            uint rng = seed + i*0x9e3779b9u;
            Surface a,b;
            float3 first,second;
            if (bounce(cam,src,cosineDirection(src.n,rng),a,first)) {
                if (any(a.diffuse > 0) && bounce(cam,a,cosineDirection(a.n,rng^0x5763b91du),b,second))
                    first += a.diffuse * cache(cam,b,1,second);
                sum += cache(cam,a,0,first);
            }
        }
        // prev_view_proj is already rebased to this camera origin.
        float3 world = src.p + cam.camera_world_pos.xyz;
        float4 clip = mul(cam.prev_view_proj, float4(src.p,1));
        float2 uv = clip.xy / max(clip.w,1e-6)*0.5 + 0.5;
        float3 radiance = sum * 0.25;
        if (historyValid(cam) && clip.w > 0 && all(uv >= 0) && all(uv < 1)) {
            uint2 tile = min(uint2(uv*extent)/8,grid-1);
            Probe old = ((Probe*)pc.last_probes)[tile.y*grid.x+tile.x];
            float3 delta = old.position.xyz - world;
            float limit = max(0.08,length(src.p)*0.018);
            if (old.position.w > 0 && dot(src.n,old.normal.xyz) > 0.91
                && abs(dot(delta,src.n)) < limit*0.45 && length(delta) < limit) {
                float count = min(old.radiance.w+1,12.0);
                radiance = lerp(old.radiance.rgb,radiance,1/count);
                probe.radiance.w = count;
            }
        }
        probe.position = float4(world,1);
        probe.normal = float4(src.n,0);
        probe.radiance = float4(radiance,max(probe.radiance.w,1));
    }
    ((Probe*)pc.probes)[index] = probe;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 extent = cam.screen_and_counts.xy;
    if (any(id.xy >= extent)) return;
    Surface s;
    if (!loadSurface(cam,id.xy,s) || !any(s.diffuse > 0)) return;
    int2 grid = int2((extent+7)/8);
    float2 loc = (float2(id.xy)-4.0)/8.0;
    float3 sum = 0;
    float total = 0;
    [unroll] for (int i=0; i<4; ++i) {
        int2 tap = int2(i & 1,i >> 1);
        int2 xy = clamp(int2(floor(loc))+tap,0,grid-1);
        Probe p = ((Probe*)pc.probes)[xy.x + xy.y*grid.x];
        float2 tent = 1-abs(frac(loc)-float2(tap));
        float plane = abs(dot(p.position.xyz-(s.p+cam.camera_world_pos.xyz),s.n));
        float w = p.position.w * tent.x * tent.y * pow(saturate(dot(s.n,p.normal.xyz)),8.0)
            * exp(-plane/max(0.08,length(s.p)*0.008));
        sum += p.radiance.xyz * w;
        total += w;
    }
    float4 indirect = gStorageImages[pc.indirect][id.xy];
    indirect.rgb += s.diffuse * sum/max(total,0.1);
    gStorageImages[pc.indirect][id.xy] = indirect;
}
