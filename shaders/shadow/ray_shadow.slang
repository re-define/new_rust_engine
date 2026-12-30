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

// 16x8 workgroup ray compaction (3.5 KiB LDS): skips sky & back-facing lanes before BVH traversal,
// executing all active sun shadow rays at 100% RT warp utilization with Morton 2x2 quad coherence.
groupshared float3 sRayOrig[128];
groupshared float3 sRayDir[128];
groupshared uint   sRayPx[128];
groupshared uint   sRayCount;

[shader("compute")]
[numthreads(128, 1, 1)]
void cs_main(uint3 gid : SV_GroupID, uint gtid : SV_GroupIndex) {
    // Two adjacent 8x8 Morton Z-Order tiles -> 16x8 tile with 2x2 quad locality.
    uint2 local = decodeMorton2D(gtid & 63u) + uint2((gtid >> 6u) * 8u, 0u);
    uint2 px = gid.xy * uint2(16u, 8u) + local;
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 size = cam.screen_and_counts.xy;
    bool inBounds = all(px < size);
    if (gtid == 0u) sRayCount = 0u;
    GroupMemoryBarrierWithGroupSync();

    bool doTrace = false;
    float3 ray_orig = float3(0.0);
    float3 dir = float3(0.0);

    if (inBounds) {
        bool tracedOrLit = false;
        if (cam.primary_shadow_light_idx < cam.screen_and_counts.z) {
            float3 n;
            float rough, alpha;
            bool foliage;
            // Defer `reconstructWorldPosFromVis64` (`inv_view_proj` 4x4 matmul) past normal/albedo/shouldTrace!
            if (unpackGbufNormal(gTextures[pc.normal].Load(int3(px, 0)), n, rough, foliage, alpha)) {
                float3 albedo;
                uint shading;
                float metallic;
                unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px, 0)), albedo, shading, metallic);
                if (shading != SHADING_EMITTER) {
                    float3 sun = cam.shadow_direction_radius.xyz;
                    bool shouldTrace = dot(n, sun) > 0.0 || shading == SHADING_FOLIAGE || shading == SHADING_TOON;
                    bool loadedMat = false;
                    GpuMaterial smat = (GpuMaterial)0;
                    if (!shouldTrace && cam.surface_bda != 0 && cam.cull_materials_bda != 0) {
                        smat = surfaceMaterial(cam, surfaceKey(cam, px));
                        loadedMat = true;
                        Lobes layers = lobes(smat, float3(0));
                        shouldTrace = layers.subsurface > 0.0 || (layers.thin && layers.transmission > 0.0);
                    }
                    float3 p;
                    if (shouldTrace && reconstructWorldPosFromVis64(cam, pc.vis64, px, size, p)) {
                        float radius = cam.shadow_direction_radius.w;
                        uint seed = mixBits(px.x + size.x * px.y) ^ cam.screen_and_counts.w;
                        float3 sunT = normalize(cross(sun, abs(sun.y) < 0.99 ? float3(0, 1, 0) : float3(1, 0, 0)));
                        float3 sunB = cross(sun, sunT);
                        float u0 = unitSample(seed);
                        float u1 = unitSample(seed ^ 0x2858a12du);
                        float phi = 6.2831853 * u0;
                        float r = sqrt(u1);
                        dir = normalize(sun + radius * (r * (sunT * cos(phi) + sunB * sin(phi))));
                        ray_orig = offsetSurface(p, n, dir);
                        // Skip 240 B `GpuMaterial` + `surface_buf` fetch on scenes without Nanite displacement!
                        if ((pc.flags & 1u) != 0u) {
                            if (!loadedMat && cam.surface_bda != 0 && cam.cull_materials_bda != 0) {
                                smat = surfaceMaterial(cam, surfaceKey(cam, px));
                                loadedMat = true;
                            }
                            if (loadedMat && (smat.extra_slots.w & MAT_FLAG_TESSELLATE_DISPLACE) != 0u) {
                                float disp_bias = clamp(smat.displacement.x + smat.displacement.y, 0.0, 0.35);
                                ray_orig += n * disp_bias;
                            }
                        }
                        doTrace = true;
                        tracedOrLit = true;
                    }
                }
            }
        }
        if (!tracedOrLit) {
            gStorageImages[pc.mask][px] = float4(1.0, 1.0, 1.0, 1.0);
        }
    }

    if (doTrace) {
        uint waveCnt = WaveActiveCountBits(true);
        uint waveOff = WavePrefixCountBits(true);
        uint base = 0u;
        if (WaveIsFirstLane()) InterlockedAdd(sRayCount, waveCnt, base);
        uint slot = WaveReadLaneFirst(base) + waveOff;
        sRayOrig[slot] = ray_orig;
        sRayDir[slot] = dir;
        sRayPx[slot] = px.x | (px.y << 16u);
    }
    GroupMemoryBarrierWithGroupSync();

    uint totalRays = sRayCount;
    if (gtid < totalRays) {
        float vis = shadowRay(cam, pc.tlas, pc.cutouts, sRayOrig[gtid], sRayDir[gtid], 10000.0) ? 0.0 : 1.0;
        uint packed = sRayPx[gtid];
        gStorageImages[pc.mask][uint2(packed & 0xFFFFu, packed >> 16u)] = float4(vis.xxx, 1.0);
    }
}
