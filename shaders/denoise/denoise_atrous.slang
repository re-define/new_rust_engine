// Modular Edge-Stopping Denoiser (NRD ReLAX / Spatial À-trous / PassThrough hot-switchable)
// Consumes slim 16 B/px Octahedral Normal + canonical `vis64_buf` reconstructed world positions!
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
    int2 tile_origin = int2(gid.xy * 8u) - int2(2, 2);
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;

    // Phase 1: Each thread loads its own interior pixel once, retaining full GBuffer/indirect
    // values in registers to eliminate all 4 post-barrier global/texture reloads.
    int2 q0 = min(int2(tid.xy), max_px);
    uint64_t v0 = vis64[uint(q0.y) * pc.width + uint(q0.x)];
    bool cValidNormal = false;
    uint cFlags = 0u;
    float3 cBase = float3(0.0);
    float4 cIndirect = float4(0.0);
    float3 cViewPos = float3(0.0);
    float3 cNormal = float3(0.0);
    if (v0 != 0ull) {
        float r0, a0;
        bool s0;
        if (unpackGbufNormal(gTextures[pc.gbuf_normal_slot].Load(int3(q0, 0)), cNormal, r0, s0, a0)) {
            cValidNormal = true;
            cIndirect = gTextures[pc.in_indirect_slot].Load(int3(q0, 0));
            uint m0;
            float mt0;
            unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(q0, 0)), cBase, m0, mt0);
            if (m0 != SHADING_EMITTER && mt0 < 0.999) {
                cViewPos = viewPosFromVis64(cam, v0, q0, inv_sz2, ndc_bias, inv_proj);
                cFlags = (m0 == SHADING_FOLIAGE) ? 2u : 1u;
            }
        }
    }
    uint centerIdx = (gtid.y + 2u) * 12u + (gtid.x + 2u);
    sFlags[centerIdx] = cFlags;
    if (cFlags != 0u) {
        sIndirect[centerIdx] = cIndirect.rgb;
        sViewPos[centerIdx] = cViewPos;
        sNormal[centerIdx] = cNormal;
    }

    // Phase 2: Cooperatively populate the 80-pixel 2-texel halo around the 8x8 interior.
    for (uint b = lane; b < 80u; b += 64u) {
        uint lx, ly;
        if (b < 24u) {
            ly = b / 12u;
            lx = b - ly * 12u;
        } else if (b < 48u) {
            uint k = b - 24u;
            uint r = k / 12u;
            ly = 10u + r;
            lx = k - r * 12u;
        } else if (b < 64u) {
            uint k = b - 48u;
            ly = 2u + (k >> 1u);
            lx = k & 1u;
        } else {
            uint k = b - 64u;
            ly = 2u + (k >> 1u);
            lx = 10u + (k & 1u);
        }
        uint idx = ly * 12u + lx;
        int2 q = clamp(tile_origin + int2(lx, ly), int2(0, 0), max_px);
        uint bFlags = 0u;
        uint64_t vq = vis64[uint(q.y) * pc.width + uint(q.x)];
        if (vq != 0ull) {
            float3 Nq;
            float rq, aq;
            bool sq;
            if (unpackGbufNormal(gTextures[pc.gbuf_normal_slot].Load(int3(q, 0)), Nq, rq, sq, aq)) {
                float3 bq;
                uint mq;
                float mtq;
                unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(q, 0)), bq, mq, mtq);
                if (mq != SHADING_EMITTER && mtq < 0.999) {
                    bFlags = (mq == SHADING_FOLIAGE) ? 2u : 1u;
                    sIndirect[idx] = gTextures[pc.in_indirect_slot].Load(int3(q, 0)).rgb;
                    sViewPos[idx] = viewPosFromVis64(cam, vq, q, inv_sz2, ndc_bias, inv_proj);
                    sNormal[idx] = Nq;
                }
            }
        }
        sFlags[idx] = bFlags;
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.width || tid.y >= pc.height) return;

    if (v0 == 0ull || !cValidNormal) {
        gStorageImages[pc.out_resolved_slot][tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    // Carry specular occlusion through the alias boundary. The half-res
    // AO image shares its memory with the output of this pass.
    float3 centerD = gTextures[pc.in_direct_slot].Load(int3(tid.xy, 0)).rgb;
    if (pc.environment != 0) centerD += unpackRadiance(((uint*)pc.environment)[tid.y * pc.width + tid.x]);

    if (cFlags == 0u) {
        gStorageImages[pc.out_resolved_slot][tid.xy] = float4(centerD, cIndirect.a);
        return;
    }

    float3 base = saturate(cBase);

    // Edge-stopping 3x3 À-trous filter on indirect illumination (keeps direct specular razor sharp).
    // Center kernel weight is `k[1] * k[1] = 0.25` (matching `k = {0.25, 0.5, 0.25}`).
    bool isFoliage = (cFlags == 2u);
    float3 N0 = cNormal;
    float3 P0 = cViewPos;
    float depth0 = max(-P0.z, 1e-4);
    float invDepth0 = rcp(depth0);
    float3 N0vScaled = isFoliage ? float3(0.0) : mul((float3x3)cam.view, N0) * invDepth0;
    float foliageInv = isFoliage ? rcp(max(depth0 * 0.12, 0.25)) : 0.0;
    float foliageNegK = -2.5 * foliageInv * foliageInv;
    float3 accumI = cIndirect.rgb * 0.25;
    float wSum = 0.25;
    const float k[3] = { 0.25, 0.5, 0.25 };

    [unroll]
    for (int dy = -1; dy <= 1; ++dy) {
        uint rowBase = uint(int(gtid.y) + 2 + dy * 2) * 12u;
        float ky = k[dy + 1];
        [unroll]
        for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            uint nIdx = rowBase + uint(int(gtid.x) + 2 + dx * 2);
            if (sFlags[nIdx] != cFlags) continue;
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
    gStorageImages[pc.out_resolved_slot][tid.xy] = float4(resolved, cIndirect.a);
}
