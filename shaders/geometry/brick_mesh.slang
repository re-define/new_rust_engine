// Stage 3B (HW Large Depth-Bucketed Bricks): UE 5.7+ Sparse `4×4×4` Voxel Brick `VK_EXT_mesh_shader`
// (`brick_mesh.slang`) — Front-to-Back sorted + `ReverseBrickBits` + 12-bone Foliage Skinning!
import core.common;
import core.skinning;

struct BrickMeshPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t visible_bricks_bda; // Front-to-Back sorted uint4[]: (inst_idx, meshlet_idx, brick_base, assembly_slot)
    uint64_t vis64_bda;          // uint64_t[width * height] canonical VisBuffer64!
    uint64_t cluster_args_bda;
    uint count_word_idx;         // Accepted scatter jobs, excluding overflow demand.
    uint pass_bit;               // 0 = pass1, 1 = pass2
};

[[vk::push_constant]] ConstantBuffer<BrickMeshPush> pc;

struct BrickVertOut {
    float4 position : SV_Position;
};

struct BrickPrimOut {
    [[vk::location(0)]] nointerpolation float3 grid_eye : LOC0;
    [[vk::location(1)]] nointerpolation float3 ray_x : LOC1;
    [[vk::location(2)]] nointerpolation float3 ray_y : LOC2;
    [[vk::location(3)]] nointerpolation float3 ray_center : LOC3;
    [[vk::location(4)]] nointerpolation uint4 rev_occ_bounds_vis : LOC4; // x: lo, y: hi, z: bounds|(hlod<<16), w: vis_base
    [[vk::location(5)]] nointerpolation float4 depth_row : LOC5;
    [[vk::location(6)]] nointerpolation float4 w_row : LOC6;
    bool cull : SV_CullPrimitive;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices BrickVertOut verts[32],
    out indices uint3 tris[16],
    out primitives BrickPrimOut prims[16]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], DAG_BRICK_LIMIT);
    bool valid = slot < total;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4 job = uint4(0u, 0u, 0u, 0xFFFF0000u);
    uint bricks = 0u;
    GpuDrawInstance inst;
    uint64_t page_bda = 0ull;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;

    if (valid) {
        job = ((uint4*)pc.visible_bricks_bda)[slot];
        inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
        fetchPagedCluster(cam, job.y, page_bda, hdr, m);
        uint m_vcnt = meshletVertexCount(m);
        uint rem = (m_vcnt > job.z) ? (m_vcnt - job.z) : 0u;
        bricks = min(rem, hardwareBrickSpan(m));
    }

    SetMeshOutputCounts(bricks * 4u, bricks * 2u);
    if (!valid || bricks == 0u) return;

    uint b_idx = gtid.x / 4u;
    uint lane = gtid.x % 4u;
    if (b_idx >= bricks) return;

    float2 screen_sz = float2(cam.screen_and_counts.xy);
    uint brick_base_lane = WaveGetLaneIndex() & ~3u;
    float2 quad_lo = float2(0.0, 0.0);
    float2 quad_hi = float2(0.0, 0.0);
    float nearest_z = 0.0;

    // Deduplicate brick transforms, 8-corner AABB projection, and `buildBrickScreenRays` (`invert3x3`)
    // onto `lane == 0` (1 lane per brick instead of 4x/2x redundant work!), broadcasting only quad bounds.
    if (lane == 0u) {
        GpuVoxelBrick* batch = (GpuVoxelBrick*)(page_bda + uint64_t(hdr.bricks_off)) + meshletVertexOffset(m) + job.z;
        GpuVoxelBrick br = batch[b_idx];

        float4x4 model;
        float4x4 grid_to_world = brickGridToWorld(cam, inst, pc.skin_mats_bda, job.w, br, model);
        float4x4 clip = mul(cam.view_proj, grid_to_world);

        uint b_packed = brickBoundsPacked(br);
        uint3 lo = (uint3(b_packed) >> uint3(0u, 2u, 4u)) & 3u;
        uint3 hi = ((uint3(b_packed) >> uint3(6u, 8u, 10u)) & 3u) + 1u;

        float2 px_lo = screen_sz;
        float2 px_hi = float2(0.0, 0.0);
        bool behind = true;
        bool any_behind = false;

        // 1 matmul + 7 additions for the 8 brick AABB corners (replaces 8 full mat4 muls!).
        float3 lo_f = float3(lo);
        float3 span_f = float3(hi - lo);
        float4 c000 = mul(clip, float4(lo_f, 1.0));
        float4 dx_c = float4(clip[0][0], clip[1][0], clip[2][0], clip[3][0]) * span_f.x;
        float4 dy_c = float4(clip[0][1], clip[1][1], clip[2][1], clip[3][1]) * span_f.y;
        float4 dz_c = float4(clip[0][2], clip[1][2], clip[2][2], clip[3][2]) * span_f.z;
        [unroll]
        for (uint k = 0u; k < 8u; ++k) {
            float4 c = c000
                + ((k & 1u) != 0u ? dx_c : float4(0.0))
                + ((k & 2u) != 0u ? dy_c : float4(0.0))
                + ((k & 4u) != 0u ? dz_c : float4(0.0));
            if (c.w > 0.05) {
                behind = false;
                float inv_w = rcp(c.w);
                float2 px = (c.xy * (0.5 * inv_w) + 0.5) * screen_sz;
                px_lo = min(px_lo, px);
                px_hi = max(px_hi, px);
                nearest_z = max(nearest_z, saturate(c.z * inv_w));
            } else {
                any_behind = true;
            }
        }

        // Exact conservative pixel-center bounds `[ceil(px_lo - 0.5 - 1e-4), floor(px_hi - 0.5 + 1e-4) + 1]`.
        if (any_behind && !behind) {
            quad_lo = float2(0.0, 0.0);
            quad_hi = screen_sz;
            nearest_z = 1.0;
        } else {
            float2 min_px = max(ceil(px_lo - (0.5 + 1e-4)), float2(0.0, 0.0));
            float2 max_px = min(floor(px_hi - (0.5 - 1e-4)), screen_sz - 1.0);
            quad_lo = min_px;
            quad_hi = max_px + 1.0;
        }
        bool visible_quad = !behind && (quad_hi.x > quad_lo.x) && (quad_hi.y > quad_lo.y) && (nearest_z > 0.0);

        uint v_base = b_idx * 4u;
        uint t_base = b_idx * 2u;
        tris[t_base + 0u] = uint3(v_base + 0u, v_base + 1u, v_base + 3u);
        tris[t_base + 1u] = uint3(v_base + 0u, v_base + 3u, v_base + 2u);

        BrickPrimOut po = (BrickPrimOut)0;
        if (!visible_quad) {
            po.cull = true;
        } else {
            float3 inv0 = float3(cam.inv_view_proj[0][0], cam.inv_view_proj[1][0], cam.inv_view_proj[2][0]);
            float3 inv1 = float3(cam.inv_view_proj[0][1], cam.inv_view_proj[1][1], cam.inv_view_proj[2][1]);
            float3 inv3 = float3(cam.inv_view_proj[0][3], cam.inv_view_proj[1][3], cam.inv_view_proj[2][3]);
            buildBrickScreenRays(
                model, br.origin_size, inv0, inv1, inv3, 2.0 / screen_sz,
                po.grid_eye, po.ray_x, po.ray_y, po.ray_center
            );
            po.rev_occ_bounds_vis = uint4(
                br.rev_occ_lo,
                br.rev_occ_hi,
                (b_packed & 0xFFFFu) | (hlodMask(inst) << 16u),
                packVisBrick(pc.pass_bit, 0u, slot, br.cell_offset - batch[0].cell_offset)
            );
            po.depth_row = clip[2];
            po.w_row = clip[3];
            po.cull = false;
        }
        prims[t_base + 0u] = po;
        prims[t_base + 1u] = po;
    }

    quad_lo = WaveReadLaneAt(quad_lo, brick_base_lane);
    quad_hi = WaveReadLaneAt(quad_hi, brick_base_lane);
    nearest_z = WaveReadLaneAt(nearest_z, brick_base_lane);

    float2 corner_px = float2(
        (lane & 1u) != 0u ? quad_hi.x : quad_lo.x,
        (lane & 2u) != 0u ? quad_hi.y : quad_lo.y
    );
    float2 corner_ndc = (corner_px / screen_sz) * 2.0 - 1.0;
    verts[b_idx * 4u + lane].position = float4(corner_ndc, nearest_z, 1.0);
}
