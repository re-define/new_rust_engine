// 3D Froxel Clustered LightGrid Culling (`light_grid_cull.slang`, ported from UE5 `LightGridInjection.usf`).
// - Partitions camera frustum into `16 × 10 × 24 = 3,840` exponential-Z clusters (`0.25m .. 650m`).
// - Dispatched `[16, 10, 24]` with `[numthreads(32, 1, 1)]`: all 32 threads cooperatively test every
//   local light (`Point`, `Spot`, `RectArea`, `DiskArea`, `TubeArea`) against the cluster's exact
//   view-space AABB, writing compact light indices directly into `light_grid_buf` (32 uints / cluster)!
// - Also records global lights (`Directional`, `SkyAmbient`) in the 16-uint header at the end of
//   `light_grid_buf` so `lighting_direct.slang` and `volumetric_fog.slang` run in `O(k)` with ZERO
//   linear scans over hundreds of scene lights!
import common;

struct LightGridPush {
    uint64_t camera_bda;
    uint64_t lights_bda;
    uint64_t light_grid_bda; // uint[3840 * 32 + 16]
    uint light_count;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<LightGridPush> pc;

static const uint LG_DIM_X = 16u;
static const uint LG_DIM_Y = 10u;
static const uint LG_DIM_Z = 24u;
static const uint LG_TOTAL_CLUSTERS = 3840u;
static const uint LG_STRIDE = 32u;      // word 0 = count (<= 31), words 1..31 = light indices
static const uint LG_GLOBAL_OFFSET = 3840u * 32u; // 16-uint global directional/sky light header
static const float LG_Z_NEAR = 0.25;
static const float LG_Z_FAR  = 650.0;

groupshared uint sCount;
groupshared uint sGlobalCount;

float3 unprojectNdcToView(GpuCamera cam, float2 ndc_xy, float view_z_pos) {
    // Reconstruct view-space ray at depth `view_z_pos` directly from perspective projection!
    float px = ndc_xy.x * view_z_pos / max(abs(cam.proj[0][0]), 1e-4);
    float py = ndc_xy.y * view_z_pos / max(abs(cam.proj[1][1]), 1e-4);
    // Account for Vulkan negative-Y projection flip if `proj[1][1] < 0`
    if (cam.proj[1][1] < 0.0) py = -py;
    return float3(px, py, -view_z_pos);
}

bool sphereIntersectsAabb(float3 center, float radius, float3 bmin, float3 bmax) {
    float3 q = clamp(center, bmin, bmax);
    float3 d = center - q;
    return dot(d, d) <= (radius * radius);
}

[shader("compute")]
[numthreads(32, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint lane : SV_GroupIndex) {
    uint cluster_idx = (groupID.z * LG_DIM_Y + groupID.y) * LG_DIM_X + groupID.x;
    uint* grid = (uint*)pc.light_grid_bda;
    uint base_off = cluster_idx * LG_STRIDE;

    if (lane == 0u) {
        sCount = 0u;
        sGlobalCount = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuLight* lights = (GpuLight*)pc.lights_bda;
    uint total_lights = pc.light_count;

    // Exact view-space AABB for this 3D frustum froxel (exponential Z slice `[z0, z1]`)
    float z0 = LG_Z_NEAR * pow(LG_Z_FAR / LG_Z_NEAR, float(groupID.z) / float(LG_DIM_Z));
    float z1 = LG_Z_NEAR * pow(LG_Z_FAR / LG_Z_NEAR, float(groupID.z + 1u) / float(LG_DIM_Z));

    float2 ndc_min = (float2(groupID.xy) / float2(LG_DIM_X, LG_DIM_Y)) * 2.0 - 1.0;
    float2 ndc_max = (float2(groupID.xy + 1u) / float2(LG_DIM_X, LG_DIM_Y)) * 2.0 - 1.0;

    float3 c000 = unprojectNdcToView(cam, float2(ndc_min.x, ndc_min.y), z0);
    float3 c110 = unprojectNdcToView(cam, float2(ndc_max.x, ndc_max.y), z0);
    float3 c001 = unprojectNdcToView(cam, float2(ndc_min.x, ndc_min.y), z1);
    float3 c111 = unprojectNdcToView(cam, float2(ndc_max.x, ndc_max.y), z1);

    float3 aabb_min = min(min(c000, c110), min(c001, c111));
    float3 aabb_max = max(max(c000, c110), max(c001, c111));

    for (uint i = lane; i < total_lights; i += 32u) {
        GpuLight l = lights[i];
        uint ltype = (uint)(l.dir_and_type.w + 0.5);
        if (ltype == 0u || ltype == 6u) {
            // Cluster 0 populates global directional/sky lights header once!
            if (cluster_idx == 0u) {
                uint gs = 0u;
                InterlockedAdd(sGlobalCount, 1u, gs);
                if (gs < 15u) {
                    grid[LG_GLOBAL_OFFSET + 1u + gs] = i;
                }
            }
            continue;
        }
        float3 lv = mul(cam.view, float4(l.pos_and_range.xyz, 1.0)).xyz;
        float r = max(l.pos_and_range.w, 0.1);
        if (ltype == 5u) {
            r += 0.5 * max(l.shape_params.y, 0.0); // Expand tube light bounding sphere by half-length
        }
        if (sphereIntersectsAabb(lv, r, aabb_min, aabb_max)) {
            uint slot = 0u;
            InterlockedAdd(sCount, 1u, slot);
            if (slot < (LG_STRIDE - 1u)) {
                grid[base_off + 1u + slot] = i;
            }
        }
    }

    GroupMemoryBarrierWithGroupSync();
    if (lane == 0u) {
        grid[base_off] = min(sCount, LG_STRIDE - 1u);
        if (cluster_idx == 0u) {
            grid[LG_GLOBAL_OFFSET] = min(sGlobalCount, 15u);
        }
    }
}
