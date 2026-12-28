import core.common;
#include "core/bsdf.slang"
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"

struct RayShadowPush {
    uint64_t camera, vis64, tlas,cutouts;
    uint normal, mask, albedo, _pad;
};
[[vk::push_constant]] ConstantBuffer<RayShadowPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 gid : SV_GroupID, uint gtid : SV_GroupIndex) {
    // Morton ZOrder2D mapping inside each 8x8 tile keeps adjacent Wave32 lanes
    // spatially coherent across 2x2 quads during BVH traversal.
    uint2 local = uint2(
        (gtid & 1u) | ((gtid & 4u) >> 1u) | ((gtid & 16u) >> 2u),
        ((gtid & 2u) >> 1u) | ((gtid & 8u) >> 2u) | ((gtid & 32u) >> 3u)
    );
    uint2 px = gid.xy * 8u + local;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 size = cam.screen_and_counts.xy;
    if (any(px >= size)) return;
    float3 p, n;
    float rough, alpha;
    bool foliage;
    float visibility = 1;
    if (cam.primary_shadow_light_idx < cam.screen_and_counts.z &&
        reconstructWorldPosFromVis64(cam, pc.vis64, px, size, p) &&
        unpackGbufNormal(gTextures[pc.normal].Load(int3(px, 0)), n, rough, foliage, alpha)) {
        float3 sun = cam.shadow_direction_radius.xyz;
        // Direct lighting evaluates the BRDF at the centre of the sun.
        // Only visibility jitters. Foliage transmits backlight and toon
        // shading uses visibility even below the Lambertian horizon.
        float3 albedo;
        uint shading;
        float metallic;
        unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px, 0)), albedo, shading, metallic);
        if (shading != SHADING_EMITTER) {
            bool shouldTrace = dot(n, sun) > 0.0 || shading == SHADING_FOLIAGE || shading == SHADING_TOON;
            bool loadedMat = false;
            GpuMaterial smat = (GpuMaterial)0;
            if (!shouldTrace && cam.surface_bda != 0 && cam.cull_materials_bda != 0) {
                uint key = surfaceKey(cam, px);
                smat = ((GpuMaterial*)cam.cull_materials_bda)[key & 1023u];
                loadedMat = true;
                Lobes layers = lobes(smat, key);
                shouldTrace = layers.subsurface > 0.0 || (layers.thin && layers.transmission > 0.0);
            }
            if (shouldTrace) {
                float radius = cam.shadow_direction_radius.w;
                uint seed = mixBits(px.x + size.x * px.y) ^ cam.screen_and_counts.w;
                float3 dir = normalize(sun + radius * sampleDisk(sun, seed));
                float3 ray_orig = offsetSurface(p, n, dir);
                // Prevent displaced micro-geometry valleys from self-shadowing against undisplaced TLAS proxy meshes.
                if (!loadedMat && cam.surface_bda != 0 && cam.cull_materials_bda != 0) {
                    uint mat_id = ((uint*)cam.surface_bda)[px.y * size.x + px.x] & 1023u;
                    smat = ((GpuMaterial*)cam.cull_materials_bda)[mat_id];
                    loadedMat = true;
                }
                if (loadedMat && (smat.extra_slots.w & MAT_FLAG_TESSELLATE_DISPLACE) != 0u) {
                    float disp_bias = clamp(smat.displacement.x + smat.displacement.y, 0.0, 0.35);
                    ray_orig += n * disp_bias;
                }
                visibility = shadowRay(cam, pc.tlas, pc.cutouts, ray_orig, dir, 10000.0) ? 0 : 1;
            }
        }
    }
    gStorageImages[pc.mask][px] = float4(visibility.xxx, 1);
}
