// Virtual Shadow Map (VSM) Screen-Space Page Request Marking Pass (`vsm_mark.slang`).
// Reconstructs camera-relative world position directly from canonical 64-bit `vis64_buf`
// Reverse-Z depth (zero `GBuf_WorldPos` bandwidth!) and marks ONLY visible virtual shadow pages!
import core.common;

struct VsmMarkPush {
    uint64_t camera_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_wanted_bda; // page requests followed by fallback receiver mask
    uint64_t vis64_bda;
    uint width;
    uint height;
};

[[vk::push_constant]] ConstantBuffer<VsmMarkPush> pc;

groupshared uint sMask[VSM_MASK_WORDS]; // 320 virtual pages = 10 × 32 bits

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex) {
    if (groupIndex < VSM_MASK_WORDS) sMask[groupIndex] = 0u;
    GroupMemoryBarrierWithGroupSync();

    if (tid.x < pc.width && tid.y < pc.height) {
        GpuCamera cam = *(GpuCamera*)pc.camera_bda;
        float3 rel_pos;
        if (reconstructWorldPosFromVis64(cam, pc.vis64_bda, tid.xy, uint2(pc.width, pc.height), rel_pos)) {
            GpuVsmFrame vsm = *(GpuVsmFrame*)pc.vsm_frame_bda;
            float3 abs_wp = rel_pos + cam.camera_world_pos.xyz;
            float2 light_xy = mul(vsm.world_to_sun, float4(abs_wp, 1.0)).xy;
            // The far map is sampled only by the surface shadow resolve.
            // Keep all visible receivers, including fallback on unallocated pages.
            float2 farUv = mul(cam.shadow_view_proj_far, float4(rel_pos, 1.0)).xy * 0.5 + 0.5;
            uint2 tile = farReceiverTile(farUv);
            uint bit = tile.y * FAR_RECEIVER_SIDE + tile.x;
            uint* receivers = ((uint*)pc.vsm_wanted_bda) + VSM_MASK_WORDS;
            uint firstBit = WaveReadLaneFirst(bit);
            if (WaveIsFirstLane() || bit != firstBit)
                InterlockedOr(receivers[bit >> 5u], 1u << (bit & 31u));

            // Interior receivers use one clipmap. Request the next level
            // across the entire transition band, including normal offset.
            uint first_l = vsmFirstLevel(vsm, light_xy);
            float2 d = abs(light_xy - vsm.view_center.xy);
            float fadeStart = float(vsm.limits.x) * 0.5 - 0.75 - VSM_BLEND_WIDTH;
            bool blend = max(d.x, d.y) + VSM_BIAS_MAX >= fadeStart * vsmPageWidth(vsm, first_l);
            uint last_l = min(first_l + uint(blend), VSM_LEVELS - 1u);
            for (uint l = first_l; l <= last_l; ++l) {
                int2 lp;
                float2 puv;
                if (vsmPageCoords(vsm, light_xy, l, lp, puv)) {
                    uint vid = l * (VSM_GRID_SIDE * VSM_GRID_SIDE) + uint(lp.y) * VSM_GRID_SIDE + uint(lp.x);
                    InterlockedOr(sMask[vid / 32u], 1u << (vid % 32u));
                }
            }
        }
    }

    GroupMemoryBarrierWithGroupSync();
    if (groupIndex < VSM_MASK_WORDS && sMask[groupIndex] != 0u) {
        uint* wanted = (uint*)pc.vsm_wanted_bda;
        InterlockedOr(wanted[groupIndex], sMask[groupIndex]);
    }
}
