// Screen-space specular for glossy surfaces, independent of the ray query provider.
// Read the current reverse-Z visibility and denoised radiance. Never sample the
// output being written, so the reflection cannot feed itself or lag behind motion.
import common;

struct ReflectionPush {
    uint64_t camera;
    uint64_t visibility;
    uint lighting;
    uint normal;
    uint albedo;
    uint sky;
    uint brdf;
    uint output;
    uint width;
    uint height;
};
[[vk::push_constant]] ConstantBuffer<ReflectionPush> pc;

float depthAt(float2 uv) {
    uint2 sz = uint2(pc.width, pc.height);
    uint2 pixel = min(uint2(saturate(uv) * float2(sz)), sz - 1);
    uint64_t v = ((uint64_t*)pc.visibility)[pixel.y * pc.width + pixel.x];
    return asfloat(uint(v >> 32ull));
}

float3 projectToScreen(float4 clip) {
    float3 ndc = clip.xyz / clip.w;
    return float3(ndc.xy * 0.5 + 0.5, ndc.z);
}

// Project once, then linearly interpolate reciprocal depth along the screen segment.
// Reject depth discontinuities instead of reflecting a foreground silhouette onto
// the surface behind it. Only read the G-buffer where the ray remains on screen.
float3 trace(float4 origin, float4 step, float rough, float2 size, out float cone) {
    cone = 0;
    float lengthLimit = lerp(94.0, 18.0, saturate(rough*rough*4.0));
    if (step.w < 0.0)
        lengthLimit = min(lengthLimit, (origin.w - 0.12) / -step.w);
    if (lengthLimit <= 0.1) return 0;
    float3 p = projectToScreen(origin);
    float3 ray = projectToScreen(origin + step * lengthLimit) - p;
    float2 edge = lerp(p.xy, 1.0 - p.xy, float2(ray.x >= 0.0 ? 1.0 : 0.0, ray.y >= 0.0 ? 1.0 : 0.0));
    float2 limits = edge / max(abs(ray.xy), 1e-6);
    ray *= saturate(min(limits.x, limits.y));
    float pixels = length(ray.xy * size);
    if (pixels < 2) return 0;
    float previous = 0;
    bool inFront = false;
    uint count = clamp(uint(pixels * 0.52), 6u, 36u);
    [loop]
    for (uint i = 1; i <= count; ++i) {
        float f = float(i) / float(count);
        float s = f * (0.22 + 0.78*f);
        float3 samplePos = p + ray * s;
        float surface = depthAt(samplePos.xy);
        if (surface <= samplePos.z) {
            previous = s;
            inFront = true;
            continue;
        }
        if (!inFront) continue;
        float low = previous, high = s;
        [unroll]
        for (uint j = 0; j < 5; ++j) {
            float mid = (low + high) * 0.5;
            float3 at = p + ray * mid;
            if (depthAt(at.xy) <= at.z) low = mid;
            else high = mid;
        }
        float3 hit = p + ray * high;
        float hitDepth = depthAt(hit.xy);
        float relativeError = (hitDepth - hit.z) / max(hitDepth, 1e-7);
        float thickness = 0.032 + 0.07 / max(origin.w, 0.5);
        inFront = false;
        if (relativeError > thickness || high * pixels < 1.8) continue;
        float2 border = min(hit.xy, 1.0-hit.xy);
        float fade = smoothstep(0.002,0.072,min(border.x,border.y));
        float confidence = fade * (1.0-smoothstep(thickness * 0.35, thickness, relativeError));
        cone = clamp(high * pixels * rough * rough * 0.38, 0.5, 5.5);
        return float3(hit.xy, confidence);
    }
    return 0;
}

float3 radiance(float2 uv) {
    return gTextures[pc.lighting].SampleLevel(gSamplers[3], uv, 0).rgb;
}

float3 reflection(GpuCamera cam, uint2 pixel) {
    float3 n, p, albedo;
    float rough, alpha, metallic;
    uint shading;
    bool sggx;
    float4 packed = gTextures[pc.normal].Load(int3(pixel,0));
    if (!unpackGbufNormal(packed,n,rough,sggx,alpha) || rough>0.43 || sggx) return 0;
    uint2 size = uint2(pc.width,pc.height);
    if (!reconstructWorldPosFromVis64(cam, pc.visibility, pixel, size, p)) return 0;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(pixel,0)), albedo,shading,metallic);
    if (shading != 0u && shading != 3u && shading != 5u) return 0;
    float3 view = normalize(-p);
    float nv = dot(n,view);
    if (nv < 0.015) return 0;
    float3 dir = reflect(-view,n);
    float4 origin = mul(cam.view_proj, float4(p + n * max(0.015,length(p)*0.00065),1));
    if (origin.w < 0.12 || origin.w > 95.0) return 0;
    float cone;
    float3 hit = trace(origin, mul(cam.view_proj,float4(dir,0)), rough, float2(size), cone);
    if (hit.z <= 0.0) return 0;
    float2 dx = float2(cone / pc.width,0);
    float2 dy = float2(0,cone / pc.height);
    float3 light = (radiance(hit.xy)*2 + radiance(hit.xy-dx) + radiance(hit.xy+dx)
                  + radiance(hit.xy-dy) + radiance(hit.xy+dy)) / 6.0;
    float2 brdf = gTextures[pc.brdf].SampleLevel(gSamplers[3],float2(saturate(nv),rough),0).rg;
    float3 response = lerp(float3(0.04),albedo,metallic) * brdf.x + brdf.y;
    float weight = hit.z * (1.0-smoothstep(0.19,0.43,rough)) * (1.0-smoothstep(52.0,95.0,origin.w));
    // Only add energy above the already resolved sky lobe. A miss retains IBL.
    float3 sky = sampleSkyPrefilter(pc.sky,dir,rough) * exp2(cam.sky_and_exposure.w) * 0.58;
    return max(min(light, float3(12.0))-sky, float3(0.0)) * response * weight;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_main(uint3 id:SV_DispatchThreadID) {
    if (id.x >= pc.width || id.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    float4 base = gTextures[pc.lighting].Load(int3(id.xy,0));
    base.rgb += reflection(cam, id.xy);
    gStorageImages[pc.output][id.xy] = base;
}
