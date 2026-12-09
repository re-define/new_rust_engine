// GPU-Driven Two-Pass Hi-Z Occlusion + Frustum + Dual-Cascade Shadow Culling + Cluster-LOD Demand Feedback!
// - Pass 0 (`pass_mode == 0`):
//     1. Main Camera 5-plane Reverse-Z Frustum test + Previous-Frame Hi-Z Occlusion test (with camera rebase!)
//        -> unoccluded emit to `indirect_main_bda`; occluded defer to `deferred_occ_bda`!
//     2. Shadow Cascade 0 (±100m) + Cascade 1 (±720m) Orthographic Frustum Culling!
//     3. GPU Cluster-LOD projected screen-space pixel error demand feedback into `stats_bda[28..31]`!
// - Pass 1 (`pass_mode == 1`):
//     Re-tests ONLY the `deferred_occ_bda` instances against the freshly-refreshed CURRENT-frame Hi-Z pyramid
//     (zero camera rebase) and recovers any newly disoccluded geometry into `indirect_pass2_bda`!
import common;

struct IndirectDrawCmd {
    uint index_count;
    uint instance_count;
    uint first_index;
    int  vertex_offset;
    uint first_instance;
};

struct CullPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t indirect_main_bda;   // Pass 0: main pass1 cmds | Pass 1: main pass2 recovery cmds
    uint64_t indirect_near_bda;
    uint64_t indirect_far_bda;
    uint64_t visible_main_bda;    // Pass 0: main pass1 vis  | Pass 1: main pass2 vis
    uint64_t visible_near_bda;
    uint64_t visible_far_bda;
    uint64_t hiz_bda;
    uint64_t deferred_occ_bda;
    uint64_t stats_bda;           // uint[32] GPU counters + Cluster-LOD/SVT feedback
    uint instance_count;
    uint hiz_width;               // half-res Hi-Z mip 0 width
    uint hiz_height;              // half-res Hi-Z mip 0 height
    uint hiz_footer_offset;
    uint pass_mode;               // 0 = Pass 1 (Frustum + Prev Hi-Z + Shadows), 1 = Pass 2 (Cur Hi-Z Recover)
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<CullPush> pc;

bool sphereInFrustum(GpuCamera cam, float3 center, float radius) {
    [unroll]
    for (int i = 0; i < 5; ++i) {
        float4 p = cam.frustum_planes[i];
        if (dot(p.xyz, center) + p.w < -radius) {
            return false;
        }
    }
    return true;
}

bool sphereInOrthoCascade(float4x4 svp, float3 center, float radius, float half_extent) {
    float4 c = mul(svp, float4(center, 1.0));
    float margin = (radius / max(half_extent, 1.0)) + 0.04;
    return abs(c.x) <= (1.0 + margin) && abs(c.y) <= (1.0 + margin);
}

// Conservative Reverse-Z Hi-Z Occlusion Test (projects tight world AABB around bounding sphere into Hi-Z mip!)
bool isOccludedByHiZ(GpuCamera cam, float3 center_rel, float radius, bool use_prev_rebase) {
    if (pc.hiz_bda == 0 || pc.hiz_width == 0u || pc.hiz_height == 0u) return false;
    // Never Hi-Z cull huge terrain/water planes or close foreground objects near the camera lens!
    if (radius > 92.0 || length(center_rel) < (radius + 10.0)) return false;

    float* hiz = (float*)pc.hiz_bda;
    if (hiz[pc.hiz_footer_offset + 19u] < 0.5) return false; // Hi-Z not yet populated on frame 0

    float4x4 vp;
    [unroll]
    for (uint col = 0u; col < 4u; ++col) {
        vp[0][col] = hiz[pc.hiz_footer_offset + col * 4u + 0u];
        vp[1][col] = hiz[pc.hiz_footer_offset + col * 4u + 1u];
        vp[2][col] = hiz[pc.hiz_footer_offset + col * 4u + 2u];
        vp[3][col] = hiz[pc.hiz_footer_offset + col * 4u + 3u];
    }

    // Rebase camera-relative center into the Hi-Z frame's camera-relative coordinate system!
    float3 c = center_rel;
    if (use_prev_rebase) {
        float3 prev_cam_pos = float3(
            hiz[pc.hiz_footer_offset + 16u],
            hiz[pc.hiz_footer_offset + 17u],
            hiz[pc.hiz_footer_offset + 18u]
        );
        c += (cam.camera_world_pos.xyz - prev_cam_pos);
    }

    float2 ndc_lo = float2(1.0, 1.0);
    float2 ndc_hi = float2(-1.0, -1.0);
    float nearest_z = 0.0; // Reverse-Z: larger Z = nearer!

    [unroll]
    for (uint k = 0u; k < 8u; ++k) {
        float3 sgn = float3(
            (k & 1u) != 0u ? 1.0 : -1.0,
            (k & 2u) != 0u ? 1.0 : -1.0,
            (k & 4u) != 0u ? 1.0 : -1.0
        );
        float4 clip = mul(vp, float4(c + sgn * radius, 1.0));
        if (clip.w <= 0.05 || clip.z >= clip.w) return false; // crosses near plane -> conservatively visible
        float3 ndc = clip.xyz / clip.w;
        ndc_lo = min(ndc_lo, ndc.xy);
        ndc_hi = max(ndc_hi, ndc.xy);
        nearest_z = max(nearest_z, ndc.z);
    }

    // If sphere straddles screen edges, conservatively keep visible
    if (ndc_lo.x < -0.98 || ndc_lo.y < -0.98 || ndc_hi.x > 0.98 || ndc_hi.y > 0.98 || ndc_lo.x > ndc_hi.x || ndc_lo.y > ndc_hi.y) {
        return false;
    }

    // Map NDC [-1, 1] -> Hi-Z mip 0 pixel coordinates [0..hiz_width-1, 0..hiz_height-1]
    uint2 sz = uint2(pc.hiz_width, pc.hiz_height);
    uint2 a = min(uint2(floor((ndc_lo * 0.5 + 0.5) * float2(sz))), sz - 1u);
    uint2 b = min(uint2(ceil((ndc_hi * 0.5 + 0.5) * float2(sz))), sz - 1u);

    uint offset = 0u;
    while ((b.x - a.x) > 1u || (b.y - a.y) > 1u) {
        offset += sz.x * sz.y;
        sz = max((sz + 1u) / 2u, uint2(1u, 1u));
        a /= 2u;
        b /= 2u;
        if (sz.x == 1u && sz.y == 1u) break;
    }

    float farthest = 1.0;
    for (uint y = a.y; y <= b.y; ++y) {
        for (uint x = a.x; x <= b.x; ++x) {
            farthest = min(farthest, hiz[offset + y * sz.x + x]);
        }
    }
    // Reverse-Z: if object's NEAREST depth is strictly further than Hi-Z's FURTHEST depth -> 100% occluded!
    return (nearest_z + 0.000015) < farthest;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint* stats = (uint*)pc.stats_bda;
    uint* deferred = (uint*)pc.deferred_occ_bda;

    if (pc.pass_mode == 1u) {
        // PASS 2: Re-test ONLY deferred occluded candidates against fresh current-frame Hi-Z!
        uint def_count = stats[5];
        if (tid.x >= def_count) return;
        uint idx = deferred[tid.x];
        GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
        float3 center = inst.bounds_sphere.xyz;
        float hiz_radius = max(inst.bounds_sphere.w, 1.0);

        if (!isOccludedByHiZ(cam, center, hiz_radius, false)) {
            IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_main_bda;
            uint* vis = (uint*)pc.visible_main_bda;
            uint slot = 0;
            InterlockedAdd(cmds[inst.batch_idx].instance_count, 1u, slot);
            vis[inst.batch_base_instance + slot] = idx;
            uint dummy;
            InterlockedAdd(stats[2], 1u, dummy); // hiz_recovered_pass2
        }
        return;
    }

    // PASS 1: Full-scene GPU Frustum + Previous-Hi-Z Occlusion + Shadow Cascades + Cluster-LOD Feedback!
    uint idx = tid.x;
    if (idx >= pc.instance_count) return;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[idx];
    // Cluster DAG + BVH assets are culled at cluster granularity by `cluster_instances` -> `cluster_bvh` -> `cluster_occlusion`!
    // Only DAG instances carrying a backface cartoon OUTLINE hull (`flags & 4`) still need a traditional indirect slot for the hull pass!
    bool is_dag_outline_only = (inst.cluster_asset_bda != 0) && ((inst.flags & 4u) != 0u);
    if (inst.cluster_asset_bda != 0 && !is_dag_outline_only) return;

    float3 center = inst.bounds_sphere.xyz;
    float radius = max(inst.bounds_sphere.w, 1.5) + 1.25;
    uint b = inst.batch_idx;
    uint base_off = inst.batch_base_instance;

    // 1. Main Camera Frustum + Pass-1 Hi-Z Occlusion Culling
    if (sphereInFrustum(cam, center, radius)) {
        uint dummy;
        InterlockedAdd(stats[0], 1u, dummy); // frustum_visible

        // Emit GPU Cluster-LOD demand feedback for visible virtual geometry instances!
        if ((inst.tags_lo & (1u << 27)) != 0u) { // EntityTags::CLUSTER_LOD
            float dist = max(length(center), 1.0);
            float proj_px = (radius * float(cam.screen_and_counts.y)) / dist;
            if (proj_px > 18.0) {
                uint unit_bit = (inst.batch_idx % 128u);
                InterlockedOr(stats[28u + (unit_bit / 32u)], 1u << (unit_bit % 32u));
                InterlockedAdd(stats[11], 1u, dummy);
            }
        }

        float hiz_radius = max(inst.bounds_sphere.w, 1.0);
        if (isOccludedByHiZ(cam, center, hiz_radius, true)) {
            uint dslot = 0;
            InterlockedAdd(stats[5], 1u, dslot);
            if (dslot < pc.instance_count) {
                deferred[dslot] = idx;
            }
            InterlockedAdd(stats[1], 1u, dummy); // hiz_culled_pass1
        } else {
            IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_main_bda;
            uint* vis = (uint*)pc.visible_main_bda;
            uint slot = 0;
            InterlockedAdd(cmds[b].instance_count, 1u, slot);
            vis[base_off + slot] = idx;
        }
    }

    // 2. Shadow Cascade 0 (±100m) GPU Orthographic Frustum Culling
    if (!is_dag_outline_only && (inst.flags & 16u) != 0u && sphereInOrthoCascade(cam.shadow_view_proj, center, radius, 100.0)) {
        IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_near_bda;
        uint* vis = (uint*)pc.visible_near_bda;
        uint slot = 0;
        InterlockedAdd(cmds[b].instance_count, 1u, slot);
        vis[base_off + slot] = idx;
        uint dummy;
        InterlockedAdd(stats[3], 1u, dummy);
    }

    // 3. Shadow Cascade 1 (±720m) GPU Orthographic Frustum Culling
    if (!is_dag_outline_only && (inst.flags & 32u) != 0u && sphereInOrthoCascade(cam.shadow_view_proj_far, center, radius, 720.0)) {
        IndirectDrawCmd* cmds = (IndirectDrawCmd*)pc.indirect_far_bda;
        uint* vis = (uint*)pc.visible_far_bda;
        uint slot = 0;
        InterlockedAdd(cmds[b].instance_count, 1u, slot);
        vis[base_off + slot] = idx;
        uint dummy;
        InterlockedAdd(stats[4], 1u, dummy);
    }
}
