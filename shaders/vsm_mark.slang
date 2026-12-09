// Virtual Shadow Map (VSM) Screen-Space Page Request Marking Pass (`vsm_mark.slang`).
// Scans the full-resolution Reverse-Z depth buffer in 8×8 threadgroups with a shared-memory
// 320-bit bitmask (5 clipmap levels × 8×8 virtual pages) and atomically marks ONLY the exact
// virtual shadow pages overlapping visible on-screen pixels (UE5 / render_lab VSM architecture!).
import common;

struct VsmMarkPush {
    uint64_t camera_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_wanted_bda; // uint[10] = 320 bits
    uint gbuf_pos_slot;
    uint width;
    uint height;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<VsmMarkPush> pc;

groupshared uint sMask[10]; // 320 virtual pages = 10 × 32 bits

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex) {
    if (groupIndex < 10u) sMask[groupIndex] = 0u;
    GroupMemoryBarrierWithGroupSync();

    if (tid.x < pc.width && tid.y < pc.height) {
        float4 pos_met = gTextures[pc.gbuf_pos_slot].Load(int3(tid.xy, 0));
        if (dot(pos_met.xyz, pos_met.xyz) > 1e-6) {
            GpuCamera cam = *(GpuCamera*)pc.camera_bda;
            GpuVsmFrame vsm = *(GpuVsmFrame*)pc.vsm_frame_bda;
            float3 abs_wp = pos_met.xyz + cam.camera_world_pos.xyz;
            float2 light_xy = mul(vsm.world_to_sun, float4(abs_wp, 1.0)).xy;
            uint first_l = vsmFirstLevel(vsm, light_xy);
            // Mark the ideal level AND next coarser fallback level so cross-clipmap blending is always smooth!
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
