import core.common;
#include "core/bsdf.slang"
#include "raytracing/ray_query.slang"
#include "raytracing/ray_coverage.slang"
#include "sampling/sequence.slang"
#include "sampling/ray_origin.slang"

struct RayShadowPush {
    uint64_t camera, vis64, tlas, cutouts;
    uint normal, mask, albedo, flags; // flags bit 0: has_tessellation
};
[[vk::push_constant]] ConstantBuffer<RayShadowPush> pc;

// Keep a ray in the lane owning its pixel. Pixel seed, reach, displacement
// and cutout tests are independent of how many other lanes need a ray.
float sunVisibility(GpuCamera cam, uint2 px) {
    uint2 size = cam.screen_and_counts.xy;
    if (cam.primary_shadow_light_idx >= cam.screen_and_counts.z) return 1.0;
    float3 n;
    float rough, alpha;
    bool sggx;
    if (!unpackGbufNormal(gTextures[pc.normal].Load(int3(px, 0)), n, rough, sggx, alpha)) return 1.0;
    float3 albedo;
    uint shading;
    float metallic;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px, 0)), albedo, shading, metallic);
    if (shading == SHADING_EMITTER) return 1.0;

    float3 sun = cam.shadow_direction_radius.xyz;
    bool front = dot(n, sun) > 0.0 || shading == SHADING_FOLIAGE || shading == SHADING_TOON;
    bool hasMaterial = cam.surface_bda != 0 && cam.cull_materials_bda != 0;
    bool displacement = (pc.flags & 1u) != 0u;
    GpuMaterial smat = (GpuMaterial)0;
    if (!front) {
        if (!hasMaterial) return 1.0;
        smat = surfaceMaterial(cam, surfaceKey(cam, px));
        Lobes layers = lobes(smat, float3(0));
        if (!(layers.subsurface > 0.0 || (layers.thin && layers.transmission > 0.0))) return 1.0;
    }

    float3 p;
    if (!reconstructWorldPosFromVis64(cam, pc.vis64, px, size, p)) return 1.0;
    float radius = cam.shadow_direction_radius.w;
    uint seed = mixBits(px.x + size.x * px.y) ^ cam.screen_and_counts.w;
    float3 dir = normalize(sun + radius * sampleDisk(sun, seed));
    // A two-sided leaf can have a smoothed shading normal almost tangent to
    // its actual triangle. Offset along the outgoing ray so wind or solar
    // sampling cannot flip the origin to the other side of the leaf.
    bool leaf = shading == SHADING_FOLIAGE && !sggx;
    float3 ray_orig = offsetSurface(p, leaf ? dir : n, dir);
    if (front && displacement && hasMaterial) smat = surfaceMaterial(cam, surfaceKey(cam, px));
    if (displacement && hasMaterial && (smat.extra_slots.w & MAT_FLAG_TESSELLATE_DISPLACE) != 0u) {
        float disp_bias = clamp(smat.displacement.x + smat.displacement.y, 0.0, 0.35);
        ray_orig += n * disp_bias;
    }
    return shadowRay(cam, pc.tlas, pc.cutouts, ray_orig, dir, 10000.0) ? 0.0 : 1.0;
}

[shader("compute")]
[numthreads(128, 1, 1)]
void cs_main(uint3 gid : SV_GroupID, uint gtid : SV_GroupIndex) {
    // Two adjacent 8x8 Morton Z-Order tiles -> 16x8 tile with 2x2 quad locality.
    uint2 local = decodeMorton2D(gtid & 63u) + uint2((gtid >> 6u) * 8u, 0u);
    uint2 px = gid.xy * uint2(16u, 8u) + local;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 size = cam.screen_and_counts.xy;
    if (any(px >= size)) return;
    float vis = sunVisibility(cam, px);
    gStorageImages[pc.mask][px] = float4(vis.xxx, 1.0);
}
