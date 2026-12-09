// Virtual Shadow Map (VSM) Dirty Physical Page Populator (`vsm_populate.slang`).
// Runs ONLY for newly allocated / invalidated `128×128` pages in `dirty[0..work-1]` (via DispatchIndirect
// or capped grid; cached pages incur ZERO compute cost!), writing world-space sun depth into the
// persistent `2048×1024` R32F VSM Physical Shadow Page Pool Atlas (`16×8 = 128` physical tiles)!
import common;

struct VsmPopPush {
    uint64_t camera_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_dirty_bda;
    uint64_t vsm_args_bda;
    uint shadow_map_near_slot;
    uint shadow_map_far_slot;
    uint out_vsm_pool_slot;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<VsmPopPush> pc;

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint* args = (uint*)pc.vsm_args_bda;
    uint dirty_count = args[2];
    uint page_idx = tid.z;
    if (page_idx >= dirty_count || tid.x >= VSM_PAGE_TEXELS || tid.y >= VSM_PAGE_TEXELS) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
    uint2 entry = ((uint2*)pc.vsm_dirty_bda)[page_idx];
    uint vid = entry.x;
    uint phys_slot = entry.y;

    uint n = f.limits.x;
    uint level = vid / (n * n);
    uint local_x = vid % n;
    uint local_y = (vid / n) % n;
    float pw = vsmPageWidth(f, level);

    // Exact world-space light XY center of this VSM physical texel!
    int2 abs_page = f.levels[level].xy + int2(int(local_x), int(local_y));
    float2 light_xy = (float2(abs_page) + (float2(tid.xy) + 0.5) / float(VSM_PAGE_TEXELS)) * pw;

    // Reconstruct a world-space point on the sun-plane at z=0, then transform into camera-relative space
    // to locate the exact UV inside our freshly rendered Near (±100m) or Far (±720m) directional shadow map!
    float3 light_right = f.world_to_sun[0].xyz;
    float3 light_up    = f.world_to_sun[1].xyz;
    float3 light_dir   = f.world_to_sun[2].xyz;
    float3 wp_on_plane = light_right * light_xy.x + light_up * light_xy.y;
    float3 rel_on_plane = wp_on_plane - cam.camera_world_pos.xyz;

    float4 sc_near = mul(cam.shadow_view_proj, float4(rel_on_plane, 1.0));
    float2 uv_near = sc_near.xy * 0.5 + 0.5;
    bool use_near = (level <= 2u)
        && uv_near.x >= 0.002 && uv_near.x <= 0.998
        && uv_near.y >= 0.002 && uv_near.y <= 0.998;

    float occluder_sun_z = -1e9;
    if (use_near) {
        float z_ndc = gTextures[pc.shadow_map_near_slot].SampleLevel(gSamplers[1], uv_near, 0).r;
        if (z_ndc > 0.0001) {
            float near_p = 1.0;
            float far_p = f.cascade_params.y;
            float eye_d = f.cascade_params.x;
            float dist_from_eye = far_p - z_ndc * (far_p - near_p);
            occluder_sun_z = f.view_center.z + eye_d - dist_from_eye;
        }
    } else {
        float4 sc_far = mul(cam.shadow_view_proj_far, float4(rel_on_plane, 1.0));
        float2 uv_far = sc_far.xy * 0.5 + 0.5;
        if (uv_far.x >= 0.001 && uv_far.x <= 0.999 && uv_far.y >= 0.001 && uv_far.y <= 0.999) {
            float z_ndc = gTextures[pc.shadow_map_far_slot].SampleLevel(gSamplers[1], uv_far, 0).r;
            if (z_ndc > 0.0001) {
                float near_p = 1.0;
                float far_p = f.cascade_params.w;
                float eye_d = f.cascade_params.z;
                float dist_from_eye = far_p - z_ndc * (far_p - near_p);
                // Far cascade texels are ~0.70m wide; apply a conservative slope-safe offset so
                // hillside & roof texels backed by Far Cascade never show shadow acne shimmer!
                occluder_sun_z = f.view_center.w + eye_d - dist_from_eye - 0.42;
            }
        }
    }

    uint2 tile_origin = uint2((phys_slot % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS, (phys_slot / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS);
    gStorageImages[pc.out_vsm_pool_slot][tile_origin + tid.xy] = float4(occluder_sun_z, 0.0, 0.0, 1.0);
}
