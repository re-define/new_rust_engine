// Screen probes and two world-space radiance caches. Level 0 stores direct
// plus another diffuse bounce. Level 1 stores direct illumination only.
import common;
#include "light_sampling.slang"
#include "surface_trace.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#endif

struct GiPush {
    uint64_t camera, vis, tlas, probes, scratch, previous, current, lights, prev_pixels, pixels;
    uint direct, indirect, normal, albedo, cells, history, motion, step_size;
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

uint traceMode() {
    return (pc.tlas != 0 ? 1u : 0u) | (pc.history != 0 ? 2u : 0u);
}

bool historyValid(GpuCamera cam) {
    uint* meta = (uint*)pc.previous + pc.cells*8;
    return pc.history == 2 && (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) == 0 &&
        meta[0] + 1u == cam.screen_and_counts.w && meta[3] == traceMode();
}

// Two independent reservoirs per world-space bucket, each updated with one
// 64-bit atomic. RGB9E5 keeps the payload, tag and priority in a single word.
// The tag includes the high bit so a cleared entry can never match a surface.
uint packIrradiance(float3 c) {
    float peak = max(c.r,max(c.g,c.b));
    uint e = uint(clamp(int(asuint(peak) >> 23) - 111,0,31));
    float scale = asfloat((151u-e)<<23); // 2^(24-e)
    uint3 rgb = uint3(min(c * scale + 0.5,511.0));
    return rgb.x | rgb.y<<9 | rgb.z<<18 | e<<27;
}

float3 unpackIrradiance(uint word) {
    uint3 rgb = uint3(word,word>>9,word>>18) & 511u;
    return float3(rgb) * asfloat(((word>>27)+103u)<<23);
}

float3 cache(GpuCamera cam, Surface s, uint level, float3 color, uint sampleId) {
    uint key = cellKey(cam,s,level);
    uint offset = (pc.cells*level + (key & (pc.cells-1))) * 2;
    uint tag = key >> 16;
    float3 result = clamp(color,0.0,32.0);
    if (historyValid(cam)) {
        uint64_t* prev = (uint64_t*)pc.previous;
        float3 total = 0;
        uint count = 0;
        [unroll] for (uint i=0; i<2; ++i) {
            uint64_t old = prev[offset+i];
            if ((uint(old >> 32) & 65535u) == tag) {
                total += unpackIrradiance(uint(old));
                count++;
            }
        }
        if (count > 0) result = lerp(total / count,result,0.22);
    }
    // First-arrival wins bias is especially visible near neon. Give each
    // sample a frame-varying rank independent of GPU workgroup scheduling.
    uint rank = mixBits(sampleId ^ (level == 0 ? 0xa1d63afbu : 0x132ecaa7u));
    uint64_t record = (uint64_t((rank & 0xffff0000u) | tag)<<32) | uint64_t(packIrradiance(result));
    InterlockedMax(((uint64_t*)pc.current)[offset + (rank & 1u)],record);
    return result;
}

float luminanceGI(float3 c) { return dot(c, float3(0.2126,0.7152,0.0722)); }

// Stratify the projected disk by area and rotate it per probe and frame.
float3 primaryDirection(float3 n, float2 rotation, uint i) {
    float3 t = normalize(cross(n, abs(n.y) < 0.99 ? float3(0,1,0) : float3(1,0,0)));
    float phi = 6.2831853 * frac(rotation.x + i * 0.61803399);
    float r2 = (i + rotation.y) * 0.25;
    return sqrt(r2)*(t*cos(phi) + cross(n,t)*sin(phi)) + sqrt(1-r2)*n;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_trace(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 extent = cam.screen_and_counts.xy;
    uint2 grid = (extent+7)/8;
    if (any(id.xy >= grid)) return;
    uint index = id.y * grid.x + id.x;
    if (index == 0) {
        uint* meta = (uint*)pc.current + pc.cells*8;
        meta[0] = cam.screen_and_counts.w;
        meta[1] = asuint(cam.jitter_and_flags.x);
        meta[2] = asuint(cam.jitter_and_flags.y);
        meta[3] = traceMode();
    }
    uint seed = mixBits(index) ^ cam.screen_and_counts.w;
    Probe probe = (Probe)0;
    Surface src;
    uint2 center = min(id.xy*8+4,extent-1);
    if (loadSurface(cam,center,src) && any(src.diffuse > 0)) {
        float2 rot = float2(unitSample(seed),unitSample(seed ^ 0x2858a12du));
        float4 sum = 0;
        [loop] for (uint i=0; i<4; ++i) {
            uint rng = seed + i*0x9e3779b9u;
            Surface a,b;
            float3 first,second;
            if (bounce(cam,src,primaryDirection(src.n,rot,i),a,first)) {
                if (any(a.diffuse > 0) && bounce(cam,a,cosineDirection(a.n,rng^0x5763b91du),b,second))
                    first += a.diffuse * cache(cam,b,1,second,rng);
                float3 c = cache(cam,a,0,first,rng);
                float l = luminanceGI(c);
                sum += float4(c,l*l);
            }
        }
        float tag = gTextures[pc.motion].Load(int3(center,0)).w;
        probe.position = float4(src.p,tag);
        probe.normal = float4(src.n,abs(mul(cam.view,float4(src.p,1)).z));
        probe.radiance = sum * 0.25;
    }
    ((Probe*)pc.probes)[index] = probe;
}

float probeWidth(GpuCamera cam, float z) {
    return max(0.003,16*z/(abs(cam.proj[1][1])*cam.screen_and_counts.y));
}

// Same-surface support, measured in projected probe spacings. Avoid large
// world coordinates and allow gradual curvature across adjacent samples.
float surfaceWeight(float3 pos, float3 n, float tag, float width, Probe p) {
    if (tag != p.position.w) return 0;
    float3 d = p.position.xyz - pos;
    float plane = abs(dot(d,n));
    float cosine = saturate(dot(n,p.normal.xyz));
    float attenuation = (2.0*plane + 0.20*length(d)) / width;
    return cosine*cosine*cosine * exp2(-attenuation);
}

float varianceGI(float4 signal) {
    float l = luminanceGI(signal.rgb);
    return max(0,signal.w-l*l);
}

// Two non-in-place à-trous steps. Carry E[L²] through the same weights as
// irradiance so that high sampling variance does not lock in noisy edges.
[shader("compute")]
[numthreads(8,8,1)]
void cs_filter(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 grid = (cam.screen_and_counts.xy+7)/8;
    if (any(id.xy >= grid)) return;
    uint index = id.x + id.y*grid.x;
    Probe c = ((Probe*)pc.probes)[index];
    if (c.position.w != 0) {
        float width = probeWidth(cam,c.normal.w)*pc.step_size;
        float4 sum = c.radiance;
        float total = 1;
        [unroll] for (int i=0; i<9; ++i) {
            if (i == 4) continue;
            int2 delta = int2(i%3,i/3)-1;
            int2 xy = int2(id.xy) + delta*int(pc.step_size);
            if (any(xy<0) || any(xy>=int2(grid))) continue;
            Probe p = ((Probe*)pc.probes)[xy.x+xy.y*grid.x];
            float w = surfaceWeight(c.position.xyz,c.normal.xyz,c.position.w,width,p);
            w *= (delta.x == 0 || delta.y == 0) ? 0.5 : 0.25;
            if (pc.step_size > 1) {
                float sigma = sqrt(varianceGI(c.radiance)+varianceGI(p.radiance));
                float diff = abs(luminanceGI(p.radiance.rgb-c.radiance.rgb));
                w *= exp2(-diff/(0.04+2*sigma));
            }
            sum += p.radiance*w;
            total += w;
        }
        c.radiance = sum/total;
    }
    ((Probe*)pc.scratch)[index] = c;
}

// Use SPIR-V packing instructions, not native fp16 or int16 arithmetic.
uint packPair(float2 v) {
    return spirv_asm { result:$$uint = OpExtInst glsl450 PackHalf2x16 $v; };
}

float2 unpackPair(uint bits) {
    return spirv_asm { result:$$float2 = OpExtInst glsl450 UnpackHalf2x16 $bits; };
}

// 16 bytes per pixel. RG/B and E[L²], linear Z, 11-bit surface signature,
// 5-bit sample age (zero is invalid), octahedral world normal.
uint4 encodePixel(float4 value, float depth, float tag, uint age, float3 n) {
    if (depth > 65504 || tag == 0 || any(!isfinite(value))) return 0;
    uint flags = packPair(float2(depth,0)) | ((uint(tag)-1u)<<16) | (age<<27);
    return uint4(packPair(value.xy),packPair(value.zw),flags,packPair(octEncode(n)));
}

float4 accumulate(GpuCamera cam, uint2 px, float3 n, float4 motion, float4 current,
                  bool covered, out uint age) {
    age = covered ? 1 : 0;
    if (motion.z <= 0 || !historyValid(cam)) return current;
    uint2 extent = cam.screen_and_counts.xy;
    uint* meta = (uint*)pc.previous + pc.cells*8;
    float2 prevJitter = asfloat(uint2(meta[1],meta[2]));
    // Motion excludes jitter. Restore the previous raster sample location.
    float2 uvDelta = 0.5*(cam.jitter_and_flags.xy-prevJitter) - motion.xy;
    float2 prevPixel = float2(px) + uvDelta*extent;
    int2 base = int2(floor(prevPixel));
    float2 f = frac(prevPixel);
    float tolerance = max(0.01, motion.z*0.003 + probeWidth(cam,motion.z)*0.20);
    // A fractional shift on a grazing plane can move the nearest depth tap
    // by many times the pixel footprint. Test the plane through the expected
    // previous hit instead of comparing two unrelated ray lengths. The first
    // two rows of the unjittered perspective transform are the signed view
    // axes scaled by focal length. Only ray differences are needed here.
    float3 rowX = cam.prev_view_proj[0].xyz;
    float3 rowY = cam.prev_view_proj[1].xyz;
    float2 slope = float2(dot(n,rowX),dot(n,rowY)) /
                   max(float2(dot(rowX,rowX),dot(rowY,rowY)),1e-6);
    float2 prevNdc = (prevPixel+0.5)*2.0/extent-1.0+prevJitter;
    float planeRay = dot(n,cam.prev_view_proj[3].xyz) + dot(slope,prevNdc);
    float2 derivative = slope*2.0/extent;
    float4 sum = 0;
    float weight = 0, frames = 0;
    [unroll] for (int i=0; i<4; ++i) {
        int2 offset = int2(i&1,i>>1);
        int2 tap = base+offset;
        if (any(tap<0) || any(tap>=int2(extent))) continue;
        uint4 data = ((uint4*)pc.prev_pixels)[tap.x+tap.y*extent.x];
        uint count = data.z>>27;
        if (count == 0 || ((data.z>>16)&2047u)+1u != uint(motion.w)) continue;
        float z = unpackPair(data.z).x;
        float dz = z-motion.z;
        float planeError = dz*planeRay + z*dot(derivative,float2(offset)-f);
        float cosine = dot(octDecode(unpackPair(data.w)),n);
        if (cosine < 0.80 || abs(dz) > max(tolerance,0.1*motion.z)
            || abs(planeError) > tolerance) continue;
        float2 tent = 1-abs(f-float2(offset));
        float w = tent.x*tent.y * saturate(5*(cosine-0.80));
        sum += float4(unpackPair(data.x),unpackPair(data.y))*w;
        frames += count*w;
        weight += w;
    }
    if (weight < 0.05) return current;
    float4 old = sum/weight;
    if (!covered) {
        // A silhouette may miss every probe. Bridge a short gap without
        // ever borrowing a sample from a different object.
        age = uint(frames/weight)*3/4;
        return age > 0 ? old : current;
    }
    // Clip history in irradiance space, before multiplying by diffuse color.
    float sigma = sqrt(varianceGI(current) + 0.15*varianceGI(old));
    float radius = 0.04 + 1.5*sigma;
    float3 delta = old.rgb-current.rgb;
    float peak = max(abs(delta.r),max(abs(delta.g),abs(delta.b)));
    float trust = saturate(radius / max(peak,0.0001));
    old = lerp(current,old,trust);
    float limit = lerp(24.0,8.0,saturate(length(motion.xy*extent)/24.0));
    age = uint(min(limit,1 + round(frames/weight * saturate(weight*2) * trust)));
    return lerp(old,current,1.0/age);
}

// A workgroup covers one probe tile. Fetch its 3x3 support once for all 64 pixels.
groupshared Probe neighborhood[9];

[shader("compute")]
[numthreads(8,8,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID, uint lane:SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 extent = cam.screen_and_counts.xy;
    uint2 grid = (extent+7)/8;
    if (lane < 9) {
        int2 xy = int2(id.xy/8) + int2(lane%3,lane/3)-1;
        Probe p = (Probe)0;
        if (all(xy>=0) && all(xy<int2(grid)))
            p = ((Probe*)pc.probes)[xy.x+xy.y*grid.x];
        neighborhood[lane] = p;
    }
    GroupMemoryBarrierWithGroupSync();
    if (any(id.xy >= extent)) return;
    uint idx = id.x + id.y*extent.x;
    Surface s;
    if (!loadSurface(cam,id.xy,s) || !any(s.diffuse > 0)) {
        if (pc.history != 0) ((uint4*)pc.pixels)[idx] = 0;
        return;
    }
    float4 motion = gTextures[pc.motion].Load(int3(id.xy,0));
    float depth = abs(mul(cam.view,float4(s.p,1)).z);
    float width = probeWidth(cam,depth);
    float2 loc = (float2(id.xy%8)-4.0)/8.0;
    float4 sum = 0;
    float total = 0;
    [unroll] for (int i=0; i<9; ++i) {
        Probe p = neighborhood[i];
        float2 delta = float2(i%3,i/3)-1-loc;
        float w = surfaceWeight(s.p,s.n,motion.w,width,p) * exp2(-1.6*dot(delta,delta));
        sum += p.radiance*w;
        total += w;
    }
    bool covered = total > 0.005;
    float4 value = covered ? sum/max(total,0.005) : float4(0);
    if (pc.history != 0) {
        uint age;
        value = accumulate(cam,id.xy,s.n,motion,value,covered,age);
        ((uint4*)pc.pixels)[idx] = encodePixel(value,depth,motion.w,age,s.n);
    }
    float4 indirect = gStorageImages[pc.indirect][id.xy];
    indirect.rgb += s.diffuse * value.rgb;
    gStorageImages[pc.indirect][id.xy] = indirect;
}
