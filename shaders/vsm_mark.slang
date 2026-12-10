// Virtual Shadow Map (VSM) Screen-Space Page Request Marking Pass (`vsm_mark.slang`).
// Reconstructs camera-relative world position directly from canonical 64-bit `vis64_buf`
// Reverse-Z depth (zero `GBuf_WorldPos` bandwidth!) and marks ONLY visible virtual shadow pages!
import common;

struct VsmMarkPush {
    uint64_t camera_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_wanted_bda; // uint[10] = 320 bits
    uint64_t vis64_bda;
    uint width;
    uint height;
};

[[vk::push_constant]] ConstantBuffer<VsmMarkPush> pc;

groupshared uint sMask[10]; // 320 virtual pages = 10 × 32 bits

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex) {
    if (groupIndex < 10u) sMask[groupIndex] = 0u;
    GroupMemoryBarrierWithGroupSync();

    if (tid.x < pc.width && tid.y < pc.height) {
        GpuCamera cam = *(GpuCamera*)pc.camera_bda;
        float3 rel_pos;
        if (reconstructWorldPosFromVis64(cam, pc.vis64_bda, tid.xy, uint2(pc.width, pc.height), rel_pos)) {
            GpuVsmFrame vsm = *(GpuVsmFrame*)pc.vsm_frame_bda;
            float3 abs_wp = rel_pos + cam.camera_world_pos.xyz;
            float2 light_xy = mul(vsm.world_to_sun, float4(abs_wp, 1.0)).xy;
            uint first_l = vsmFirstLevel(vsm, light_xy);
            uint last_l = min(first_l + 1u, VSM_LEVELS - 1u);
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
    if (groupIndex < 10u && sMask[groupIndex] != 0u) {
        uint* wanted = (uint*)pc.vsm_wanted_bda;
        InterlockedOr(wanted[groupIndex], sMask[groupIndex]);
    }
}
