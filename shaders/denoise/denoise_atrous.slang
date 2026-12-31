// Spatial À-trous filter. When disabled, only composite HDR lighting and pass AO through.
import core.common;

struct DenoisePush {
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint64_t environment;
    uint in_direct_slot;
    uint in_indirect_slot;
    uint gbuf_normal_slot;
    uint out_resolved_slot;
    uint width;
    uint height;
    uint mode; // 0 = pass-through, 1 = spatial edge-stopping atrous
    uint albedo;
};

[[vk::push_constant]] ConstantBuffer<DenoisePush> pc;

float3 viewPosFromVis64(GpuCamera cam, uint64_t v64, int2 px, float2 inv_sz2, float2 ndc_bias, float2 inv_proj) {
    float rev_z = asfloat(uint(v64 >> 32ull));
    float view_z = cam.cull_limits.w / max(rev_z, 1e-7);
    float2 ndc = (float2(px) + 0.5) * inv_sz2 + ndc_bias;
    return float3(ndc * (view_z * inv_proj), -view_z);
}

// 12x12 SoA LDS tile (40 B/entry = 5,760 B) for [8,8,1] stride-2 3x3 edge-stopping À-trous filter.
groupshared uint   sFlags[144]; // 0 = sky/invalid/emitter/metal, 1 = diffuse, 2 = foliage
groupshared float3 sIndirect[144];
groupshared float3 sViewPos[144];
groupshared float3 sNormal[144];

struct DiffuseTap {
    bool valid;
    uint flags;
    float3 base;
    float4 indirect;
    float3 position;
    float3 normal;
};

// Centers keep the data used after the barrier. An emitter or metal still
// needs center AO, but cannot contribute any radiance as a neighbor.
DiffuseTap stageDiffuse<let CENTER : bool>(
    GpuCamera cam, int2 q, uint idx, float2 inv_sz2, float2 ndc_bias, float2 inv_proj
) {
    DiffuseTap t = (DiffuseTap)0;
    sFlags[idx] = 0;
    uint64_t vis = ((uint64_t*)pc.vis64_bda)[uint(q.y) * pc.width + uint(q.x)];
    if (vis == 0ull) return t;

    float rough, alpha;
    bool sggx;
    if (!unpackGbufNormal(gTextures[pc.gbuf_normal_slot].Load(int3(q, 0)), t.normal, rough, sggx, alpha)) return t;
    t.valid = true;
    uint model;
    float metal;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(q, 0)), t.base, model, metal);
    bool diffuse = model != SHADING_EMITTER && metal < 0.999;
    if (CENTER || diffuse) t.indirect = gTextures[pc.in_indirect_slot].Load(int3(q, 0));
    if (!diffuse) return t;
    t.flags = model == SHADING_FOLIAGE ? 2u : 1u;
    t.position = viewPosFromVis64(cam, vis, q, inv_sz2, ndc_bias, inv_proj);
    sFlags[idx] = t.flags;
    sIndirect[idx] = t.indirect.rgb;
    sViewPos[idx] = t.position;
    sNormal[idx] = t.normal;
    return t;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    // Workgroup-uniform fast path for pass-through mode (skips LDS population and barrier).
    if (pc.mode == 0u) {
        if (tid.x >= pc.width || tid.y >= pc.height) return;
        float3 centerD = gTextures[pc.in_direct_slot].Load(int3(tid.xy, 0)).rgb;
        if (pc.environment != 0) centerD += unpackRadiance(((uint*)pc.environment)[tid.y * pc.width + tid.x]);
        float4 indirect = gTextures[pc.in_indirect_slot].Load(int3(tid.xy, 0));
        float3 base;
        uint model;
        float metal;
        unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(tid.xy, 0)), base, model, metal);
        base = model == SHADING_EMITTER ? float3(0) : saturate(base);
        gStorageImages[pc.out_resolved_slot][tid.xy] = float4(centerD + base * indirect.rgb, indirect.a);
        return;
    }

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float2 inv_proj = rcp(float2(cam.proj[0][0], cam.proj[1][1]));
    float2 inv_sz2 = 2.0 / float2(pc.width, pc.height);
    float2 ndc_bias = cam.jitter_and_flags.xy - 1.0;
    int2 max_px = int2(int(pc.width) - 1, int(pc.height) - 1);
    // A stride-2 kernel never needs the opposite row parity. Pair vertical
    // workgroups over 16 rows and keep lanes contiguous in X. Only a final
    // unpaired workgroup uses unit row stride and both halo rows per side.
    uint firstRow = (gid.y & ~1u) * 8u + (gid.y & 1u);
    bool paired = (gid.y & 1u) != 0u || firstRow + 8u < pc.height;
    uint rowStride = paired ? 2u : 1u;
    uint2 pixel = uint2(tid.x, firstRow + gtid.y * rowStride);
    uint centerIdx = (gtid.y + 2u) * 12u + gtid.x + 2u;
    DiffuseTap center = stageDiffuse<true>(
        cam, min(int2(pixel), max_px), centerIdx, inv_sz2, ndc_bias, inv_proj
    );

    // Side columns occupy 32 lanes. One halo row per side takes 24 more
    // lanes, plus 24 for the unpaired tail.
    uint haloCount = paired ? 56u : 80u;
    for (uint b = lane; b < haloCount; b += 64u) {
        uint lx, ly;
        if (b < 32u) {
            lx = (b & 3u) + ((b & 2u) << 2u); // 0, 1, 10, 11
            ly = 2u + (b >> 2u);
        } else {
            uint r = (b - 32u) / 12u;
            lx = (b - 32u) % 12u;
            ly = (r & 1u) == 0u ? 1u - (r >> 1u) : 10u + (r >> 1u);
        }
        int2 q = int2(gid.x * 8u, firstRow) + (int2(lx, ly) - 2) * int2(1, rowStride);
        stageDiffuse<false>(cam, clamp(q, int2(0), max_px), ly * 12u + lx, inv_sz2, ndc_bias, inv_proj);
    }
    GroupMemoryBarrierWithGroupSync();

    if (pixel.x >= pc.width || pixel.y >= pc.height) return;

    if (!center.valid) {
        gStorageImages[pc.out_resolved_slot][pixel] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    // Carry specular occlusion through the alias boundary. The half-res
    // AO image shares its memory with the output of this pass.
    float3 centerD = gTextures[pc.in_direct_slot].Load(int3(pixel, 0)).rgb;
    if (pc.environment != 0) centerD += unpackRadiance(((uint*)pc.environment)[pixel.y * pc.width + pixel.x]);

    if (center.flags == 0u) {
        gStorageImages[pc.out_resolved_slot][pixel] = float4(centerD, center.indirect.a);
        return;
    }

    float3 base = saturate(center.base);

    // Edge-stopping 3x3 À-trous filter on indirect illumination (keeps direct specular razor sharp).
    // Center kernel weight is `k[1] * k[1] = 0.25` (matching `k = {0.25, 0.5, 0.25}`).
    bool isFoliage = (center.flags == 2u);
    float3 N0 = center.normal;
    float3 P0 = center.position;
    float depth0 = max(-P0.z, 1e-4);
    float invDepth0 = rcp(depth0);
    float3 N0vScaled = isFoliage ? float3(0.0) : mul((float3x3)cam.view, N0) * invDepth0;
    float foliageInv = isFoliage ? rcp(max(depth0 * 0.12, 0.25)) : 0.0;
    float foliageNegK = -2.5 * foliageInv * foliageInv;
    float3 accumI = center.indirect.rgb * 0.25;
    float wSum = 0.25;
    const float k[3] = { 0.25, 0.5, 0.25 };

    [unroll]
    for (int dy = -1; dy <= 1; ++dy) {
        uint rowBase = uint(int(gtid.y) + 2 + dy * (paired ? 1 : 2)) * 12u;
        float ky = k[dy + 1];
        [unroll]
        for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            uint nIdx = rowBase + uint(int(gtid.x) + 2 + dx * 2);
            if (sFlags[nIdx] != center.flags) continue;
            float3 nbPos = sViewPos[nIdx];
            float3 nbNrm = sNormal[nIdx];
            float3 dP = nbPos - P0;
            float wn, wp;
            if (isFoliage) {
                // Curled thin leaves have rapidly varying two-sided normals;
                // soft normal weighting + depth-normalized 3D proximity smooths GI variance
                // across adjacent leaves without bleeding background walls.
                wn = 0.25 + 0.75 * abs(dot(N0, nbNrm));
                wp = exp(dot(dP, dP) * foliageNegK);
            } else {
                wn = saturate(dot(N0, nbNrm));
                wn *= wn; wn *= wn; wn *= wn; wn *= wn; // x^16 via 4 squarings
                float plane_dz = dot(dP, N0vScaled);
                float rel_z = (nbPos.z - P0.z) * invDepth0;
                wp = exp2(-10000.0 * plane_dz * plane_dz - 120.0 * rel_z * rel_z);
            }
            float w = (k[dx + 1] * ky) * wn * wp;
            accumI += sIndirect[nIdx] * w;
            wSum += w;
        }
    }

    float3 resolved = centerD + base * accumI / max(wSum, 1e-4);
    gStorageImages[pc.out_resolved_slot][pixel] = float4(resolved, center.indirect.a);
}
