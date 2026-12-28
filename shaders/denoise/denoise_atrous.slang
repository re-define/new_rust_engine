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

// 12x12 LDS tile for [8,8,1] stride-2 3x3 edge-stopping À-trous filter (cuts neighbor global/texture loads ~4x!).
struct AtrousTile {
    float3 indirect;
    uint   flags; // 0 = sky/invalid/emitter/metal, 1 = diffuse, 2 = foliage
    float3 viewPos;
    float  _pad0;
    float3 normal;
    float  _pad1;
};
groupshared AtrousTile sAtrous[144];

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

    // Cooperatively populate 12x12 LDS tile (144 entries / 64 threads = 2.25 fetches/thread).
    for (uint i = lane; i < 144u; i += 64u) {
        uint ly = i / 12u;
        uint lx = i - ly * 12u;
        int2 q = clamp(tile_origin + int2(lx, ly), int2(0, 0), max_px);
        AtrousTile entry;
        entry.indirect = float3(0.0);
        entry.flags = 0u;
        entry.viewPos = float3(0.0);
        entry._pad0 = 0.0;
        entry.normal = float3(0.0);
        entry._pad1 = 0.0;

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
                    entry.indirect = gTextures[pc.in_indirect_slot].Load(int3(q, 0)).rgb;
                    entry.viewPos = viewPosFromVis64(cam, vq, q, inv_sz2, ndc_bias, inv_proj);
                    entry.normal = Nq;
                    entry.flags = (mq == SHADING_FOLIAGE) ? 2u : 1u;
                }
            }
        }
        sAtrous[i] = entry;
    }
    GroupMemoryBarrierWithGroupSync();

    if (tid.x >= pc.width || tid.y >= pc.height) return;

    uint64_t v0 = vis64[tid.y * pc.width + tid.x];
    if (v0 == 0ull) {
        gStorageImages[pc.out_resolved_slot][tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    // Carry specular occlusion through the alias boundary. The half-res
    // AO image shares its memory with the output of this pass.
    float3 centerD = gTextures[pc.in_direct_slot].Load(int3(tid.xy, 0)).rgb;
    if (pc.environment != 0) centerD += unpackRadiance(((uint*)pc.environment)[tid.y * pc.width + tid.x]);
    float4 indirect = gTextures[pc.in_indirect_slot].Load(int3(tid.xy, 0));

    uint centerIdx = (gtid.y + 2u) * 12u + (gtid.x + 2u);
    AtrousTile cTile = sAtrous[centerIdx];
    if (cTile.flags == 0u) {
        // Sky/invalid normal, pure emitter, or pure metal: check if normal was invalid vs emitter/metal.
        float3 Ncheck;
        float rcheck, acheck;
        bool scheck;
        if (!unpackGbufNormal(gTextures[pc.gbuf_normal_slot].Load(int3(tid.xy, 0)), Ncheck, rcheck, scheck, acheck)) {
            gStorageImages[pc.out_resolved_slot][tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
        } else {
            gStorageImages[pc.out_resolved_slot][tid.xy] = float4(centerD, indirect.a);
        }
        return;
    }

    float3 base;
    uint model;
    float metal;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(tid.xy, 0)), base, model, metal);
    base = saturate(base);

    // Edge-stopping 3x3 À-trous filter on indirect illumination (keeps direct specular razor sharp).
    // Center kernel weight is `k[1] * k[1] = 0.25` (matching `k = {0.25, 0.5, 0.25}`).
    bool isFoliage = (cTile.flags == 2u);
    float3 N0 = cTile.normal;
    float3 P0 = cTile.viewPos;
    float3 N0v = mul((float3x3)cam.view, N0);
    float depth0 = max(-P0.z, 1e-4);
    float3 accumI = cTile.indirect * 0.25;
    float wSum = 0.25;
    const float k[3] = { 0.25, 0.5, 0.25 };

    [unroll]
    for (int dy = -1; dy <= 1; ++dy) {
        [unroll]
        for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            uint nIdx = uint(int(gtid.y) + 2 + dy * 2) * 12u + uint(int(gtid.x) + 2 + dx * 2);
            AtrousTile nb = sAtrous[nIdx];
            if (nb.flags != cTile.flags) continue;
            float3 dP = nb.viewPos - P0;
            float wn, wp;
            if (isFoliage) {
                // Curled thin leaves have rapidly varying two-sided normals;
                // soft normal weighting + depth-normalized 3D proximity smooths GI variance
                // across adjacent leaves without bleeding background walls.
                wn = 0.25 + 0.75 * abs(dot(N0, nb.normal));
                float rel3 = length(dP) / max(depth0 * 0.12, 0.25);
                wp = exp(-rel3 * rel3 * 2.5);
            } else {
                wn = saturate(dot(N0, nb.normal));
                wn *= wn; wn *= wn; wn *= wn; wn *= wn; // x^16 via 4 squarings
                float plane_dz = dot(dP, N0v) / depth0;
                float rel_z = abs(nb.viewPos.z - P0.z) / depth0;
                wp = exp2(-10000.0 * plane_dz * plane_dz - 120.0 * rel_z * rel_z);
            }
            float w = k[dx + 1] * k[dy + 1] * wn * wp;
            accumI += nb.indirect * w;
            wSum += w;
        }
    }

    float3 resolved = centerD + base * accumI / max(wSum, 1e-4);
    gStorageImages[pc.out_resolved_slot][tid.xy] = float4(resolved, indirect.a);
}
