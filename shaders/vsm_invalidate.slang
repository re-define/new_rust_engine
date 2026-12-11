// Virtual Shadow Map (VSM) GPU Dynamic Instance Invalidation Pass (`vsm_invalidate.slang`).
// Ported from UE5 `VSMStaticCaching`:
// - Iterates active instances in `instances_gpu_buf`, immediately skipping static geometry!
// - For moving or skinned shadow-casting instances (`prev_model_idx != 0xFFFFFFFF || skin_offset != 0xFFFFFFFF`),
//   projects their world bounding sphere across all 5 VSM clipmap levels and atomically sets dirty bits in
//   `vsm_dynamic_mask_buf` (`uint[10]`, 320 bits)!
// - Static pages without overlapping dynamic entities remain 100% cached in Static Slice 0 (ZERO re-render!).
import common;

struct VsmInvalidPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_dynamic_mask_bda; // uint[10] = 320 bits
    uint instance_count;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<VsmInvalidPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i >= pc.instance_count) return;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[i];
    if (instIsTombstone(inst)) return;

    // Static geometry and rooted static-skin instances (`INST_FLAG_VSM_STATIC_SKIN`) stay on Static Slice 0;
    // ONLY moving transforms and dynamic skinned characters invalidate Dynamic Slice 1!
    uint flags = instFlags(inst);
    bool casts_shadow = (flags & INST_FLAG_CAST_SHADOW_NEAR) != 0u;
    bool vsm_static_skin = (flags & INST_FLAG_VSM_STATIC_SKIN) != 0u;
    bool is_dynamic = (inst.prev_model_idx != 0xFFFFFFFFu)
        || ((inst.skin_offset != 0xFFFFFFFFu) && !vsm_static_skin);
    if (!casts_shadow || !is_dynamic) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
    uint* dyn_mask = (uint*)pc.vsm_dynamic_mask_bda;

    float3 rel_c = instBoundsCenterRel(inst, cam);
    float3 abs_c = rel_c + cam.camera_world_pos.xyz;
    float r = max(inst.bounds_sphere.w, 0.5) + 0.75; // Conservative skinning/motion margin

    float2 light_c = mul(f.world_to_sun, float4(abs_c, 1.0)).xy;
    int n = int(f.limits.x);

    [unroll]
    for (uint l = 0u; l < VSM_LEVELS; ++l) {
        float pw = max(vsmPageWidth(f, l), 1.0);
        float2 p_min = (light_c - float2(r, r)) / pw - float2(f.levels[l].xy);
        float2 p_max = (light_c + float2(r, r)) / pw - float2(f.levels[l].xy);
        int2 lo = max(int2(floor(p_min)), int2(0, 0));
        int2 hi = min(int2(floor(p_max)), int2(n - 1, n - 1));
        if (lo.x > hi.x || lo.y > hi.y) continue;

        for (int py = lo.y; py <= hi.y; ++py) {
            for (int px = lo.x; px <= hi.x; ++px) {
                uint vid = l * uint(n * n) + uint(py) * uint(n) + uint(px);
                InterlockedOr(dyn_mask[vid / 32u], 1u << (vid % 32u));
            }
        }
    }
}
