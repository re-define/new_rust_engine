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

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;

    float3 centerD = gTextures[pc.in_direct_slot].Load(int3(tid.xy, 0)).rgb;
    if (pc.environment != 0) centerD += unpackRadiance(((uint*)pc.environment)[tid.y * pc.width + tid.x]);
    // Carry specular occlusion through the alias boundary. The half-res
    // AO image shares its memory with the output of this pass.
    float4 indirect = gTextures[pc.in_indirect_slot].Load(int3(tid.xy, 0));
    float3 centerI = indirect.rgb;
    float3 base;
    uint model;
    float metal;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(tid.xy, 0)), base, model, metal);
    base = model == SHADING_EMITTER ? float3(0) : saturate(base);
    if (pc.mode == 0u) {
        gStorageImages[pc.out_resolved_slot][tid.xy] = float4(centerD + base * centerI, indirect.a);
        return;
    }

    uint64_t v0 = ((uint64_t*)pc.vis64_bda)[tid.y * pc.width + tid.x];
    float4 n0 = gTextures[pc.gbuf_normal_slot].Load(int3(tid.xy, 0));
    float3 N0;
    float r0, a0;
    bool s0;
    if (v0 == 0ull || !unpackGbufNormal(n0, N0, r0, s0, a0)) {
        gStorageImages[pc.out_resolved_slot][tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float2 inv_proj = rcp(float2(cam.proj[0][0], cam.proj[1][1]));
    float2 inv_sz2 = 2.0 / float2(pc.width, pc.height);
    float2 ndc_bias = cam.jitter_and_flags.xy - 1.0;
    // View space is an orthonormal rotation of camera-relative world space (preserves |Pq - P0|^2).
    float3 P0 = viewPosFromVis64(cam, v0, int2(tid.xy), inv_sz2, ndc_bias, inv_proj);

    // Edge-stopping 3x3 À-trous filter on indirect illumination (keeps direct specular razor sharp)
    bool isFoliage = (model == SHADING_FOLIAGE);
    float3 accumI = centerI;
    float wSum = 1.0;
    const float k[3] = { 0.25, 0.5, 0.25 };
    int2 max_px = int2(int(pc.width) - 1, int(pc.height) - 1);
    [unroll]
    for (int dy = -1; dy <= 1; ++dy) {
        [unroll]
        for (int dx = -1; dx <= 1; ++dx) {
            if (dx == 0 && dy == 0) continue;
            int2 q = clamp(int2(tid.xy) + int2(dx, dy) * 2, int2(0, 0), max_px);
            uint64_t vq = ((uint64_t*)pc.vis64_bda)[uint(q.y) * pc.width + uint(q.x)];
            if (vq == 0ull) continue;
            float4 nq = gTextures[pc.gbuf_normal_slot].Load(int3(q, 0));
            float3 Nq;
            float rq, aq;
            bool sq;
            if (!unpackGbufNormal(nq, Nq, rq, sq, aq)) continue;
            float3 Pq = viewPosFromVis64(cam, vq, q, inv_sz2, ndc_bias, inv_proj);
            float3 dP = Pq - P0;
            float wn, wp;
            if (isFoliage) {
                float3 bq;
                uint mq;
                float mtq;
                unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(q, 0)), bq, mq, mtq);
                if (mq != SHADING_FOLIAGE) continue;
                // Curled thin leaves have rapidly varying two-sided normals;
                // soft normal weighting + tighter 3D proximity smooths GI variance
                // across adjacent leaves without bleeding background walls.
                wn = 0.25 + 0.75 * abs(dot(N0, Nq));
                wp = exp(-dot(dP, dP) * 2.5);
            } else {
                wn = saturate(dot(N0, Nq));
                wn *= wn; wn *= wn; wn *= wn; wn *= wn; // x^16 via 4 squarings
                wp = exp(-dot(dP, dP) * 1.5);
            }
            float w = k[dx + 1] * k[dy + 1] * wn * wp;
            accumI += gTextures[pc.in_indirect_slot].Load(int3(q, 0)).rgb * w;
            wSum += w;
        }
    }

    float3 resolved = centerD + base * accumI / max(wSum, 1e-4);
    gStorageImages[pc.out_resolved_slot][tid.xy] = float4(resolved, indirect.a);
}
