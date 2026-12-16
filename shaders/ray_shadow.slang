import common;
#include "bsdf.slang"
#include "ray_query.slang"
#include "ray_coverage.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"

struct RayShadowPush {
    uint64_t camera, vis64, tlas,cutouts;
    uint normal, mask, albedo, _pad;
};
[[vk::push_constant]] ConstantBuffer<RayShadowPush> pc;

[shader("compute")]
[numthreads(8,8,1)]
void cs_main(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 size = cam.screen_and_counts.xy;
    if (any(id.xy >= size)) return;
    float3 p, n;
    float rough, alpha;
    bool foliage;
    float visibility = 1;
    if (cam.primary_shadow_light_idx < cam.screen_and_counts.z &&
        reconstructWorldPosFromVis64(cam, pc.vis64, id.xy, size, p) &&
        unpackGbufNormal(gTextures[pc.normal].Load(int3(id.xy,0)), n, rough, foliage, alpha)) {
        float3 sun = cam.shadow_direction_radius.xyz;
        // Direct lighting evaluates the BRDF at the centre of the sun.
        // Only visibility jitters. Foliage transmits backlight and toon
        // shading uses visibility even below the Lambertian horizon.
        float3 albedo;
        uint shading;
        float metallic;
        unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(id.xy,0)), albedo, shading, metallic);
        Lobes layers=pixelLobes(cam,id.xy);
        bool twoSided = shading==SHADING_FOLIAGE || shading==SHADING_TOON ||
            layers.subsurface>0 || (layers.thin && layers.transmission>0);
        if (shading != SHADING_EMITTER && (twoSided || dot(n, sun) > 0)) {
            float radius = cam.shadow_direction_radius.w;
            uint seed = mixBits(id.x + size.x * id.y) ^ cam.screen_and_counts.w;
            float3 dir = normalize(sun + radius * sampleDisk(sun, seed));
            visibility = shadowRay(cam,pc.tlas,pc.cutouts, offsetSurface(p,n,dir), dir, 10000.0) ? 0 : 1;
        }
    }
    gStorageImages[pc.mask][id.xy] = float4(visibility.xxx,1);
}
