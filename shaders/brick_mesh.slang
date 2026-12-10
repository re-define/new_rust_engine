// Stage 3B (HW Large Depth-Bucketed Bricks): UE 5.7+ Sparse `4×4×4` Voxel Brick `VK_EXT_mesh_shader`
// (`brick_mesh.slang`) — Front-to-Back sorted + `ReverseBrickBits` + 12-bone Foliage Skinning!
import common;

struct BrickMeshPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t visible_bricks_bda; // Front-to-Back sorted uint4[]: (inst_idx, meshlet_idx, brick_base, packed_fade)
    uint64_t vis64_bda;          // uint64_t[width * height] canonical VisBuffer64!
    uint64_t cluster_args_bda;   // uint[128]
    uint count_word_idx;         // 35 = pass1, 39 = pass2
    uint pass_bit;               // 0 = pass1, 1 = pass2
};

[[vk::push_constant]] ConstantBuffer<BrickMeshPush> pc;

struct BrickVertOut {
    float4 position : SV_Position;
};

struct BrickPrimOut {
    [[vk::location(0)]] nointerpolation float4 grid_eye_size : LOC0;
    [[vk::location(1)]] nointerpolation float3 ray_x : LOC1;
    [[vk::location(2)]] nointerpolation float3 ray_y : LOC2;
    [[vk::location(3)]] nointerpolation float3 ray_center : LOC3;
    [[vk::location(4)]] nointerpolation uint4 rev_occ_bounds_off : LOC4; // x: rev_occ_lo, y: rev_occ_hi, z: bounds, w: cell_off
    [[vk::location(5)]] nointerpolation uint4 vis_ids : LOC5;
    [[vk::location(6)]] nointerpolation float4 depth_row : LOC6;
    [[vk::location(7)]] nointerpolation float4 w_row : LOC7;
    [[vk::location(8)]] nointerpolation uint2 cells_bda_u2 : LOC8;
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
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], 524288u);
    bool valid = slot < total;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4 job = uint4(0u, 0u, 0u, 0xFFFF0000u);
    uint bricks = 0u;
    GpuDrawInstance inst;
    GpuClusterAsset asset;
    GpuMeshlet m;

    if (valid) {
        job = ((uint4*)pc.visible_bricks_bda)[slot];
        inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
        GpuMeshTableEntry mesh = instMesh(inst, cam);
        asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
        m = ((GpuMeshlet*)asset.meshlets_bda)[job.y];
        uint rem = (m.vertex_count > job.z) ? (m.vertex_count - job.z) : 0u;
        bricks = min(rem, 8u);
    }

    SetMeshOutputCounts(bricks * 4u, bricks * 2u);
    if (!valid || bricks == 0u) return;

    uint b_idx = gtid.x / 4u;
    uint lane = gtid.x % 4u;
    if (b_idx >= bricks) return;

    GpuVoxelBrick br = ((GpuVoxelBrick*)asset.bricks_bda)[m.vertex_offset + job.z + b_idx];

    // Apply hierarchical 12-bone botanical foliage skinning (`br.joint_idx` -> ZERO WPO!)
    float4x4 model = instModelRel(inst, cam);
    uint skin_cnt = instSkinCount(inst);
    if (inst.skin_offset != 0xFFFFFFFFu && pc.skin_mats_bda != 0 && skin_cnt > 0u) {
        uint j = min(br.joint_idx, skin_cnt - 1u);
        float4x4 bone = ((float4x4*)pc.skin_mats_bda)[inst.skin_offset + j];
        model = mul(model, bone);
    }

    float s = br.origin_size.w;
    float4x4 grid_mat = float4x4(
        s, 0.0, 0.0, br.origin_size.x,
        0.0, s, 0.0, br.origin_size.y,
        0.0, 0.0, s, br.origin_size.z,
        0.0, 0.0, 0.0, 1.0
    );
    float4x4 grid_to_world = mul(model, grid_mat);
    float4x4 clip = mul(cam.view_proj, grid_to_world);

    uint3 lo = (uint3(br.bounds_packed) >> uint3(0u, 2u, 4u)) & 3u;
    uint3 hi = ((uint3(br.bounds_packed) >> uint3(6u, 8u, 10u)) & 3u) + 1u;
    float2 screen_sz = float2(cam.screen_and_counts.xy);

    float2 px_lo = screen_sz;
    float2 px_hi = float2(0.0, 0.0);
    float nearest_z = 0.0;
    bool behind = true;
    bool any_behind = false;
    [unroll]
    for (uint k = 0u; k < 8u; ++k) {
        float3 gp = float3(
            (k & 1u) != 0u ? float(hi.x) : float(lo.x),
            (k & 2u) != 0u ? float(hi.y) : float(lo.y),
            (k & 4u) != 0u ? float(hi.z) : float(lo.z)
        );
        float4 c = mul(clip, float4(gp, 1.0));
        if (c.w > 0.05) {
            behind = false;
            float3 ndc = c.xyz / c.w;
            float2 px = (ndc.xy * 0.5 + 0.5) * screen_sz;
            px_lo = min(px_lo, px);
            px_hi = max(px_hi, px);
            nearest_z = max(nearest_z, saturate(ndc.z));
        } else {
            any_behind = true;
        }
    }
    if (any_behind) nearest_z = 1.0;

    px_lo = clamp(floor(px_lo) - 0.5, float2(0.0, 0.0), screen_sz);
    px_hi = clamp(ceil(px_hi) + 0.5, float2(0.0, 0.0), screen_sz);
    bool visible_quad = !behind && (px_hi.x > px_lo.x) && (px_hi.y > px_lo.y) && (nearest_z > 0.0);

    float2 corner_px = float2(
        (lane & 1u) != 0u ? px_hi.x : px_lo.x,
        (lane & 2u) != 0u ? px_hi.y : px_lo.y
    );
    float2 corner_ndc = (corner_px / screen_sz) * 2.0 - 1.0;
    uint v_base = b_idx * 4u;
    verts[v_base + lane].position = float4(corner_ndc, nearest_z, 1.0);

    if (lane < 2u) {
        uint t_idx = b_idx * 2u + lane;
        tris[t_idx] = (lane == 0u)
            ? uint3(v_base + 0u, v_base + 1u, v_base + 3u)
            : uint3(v_base + 0u, v_base + 3u, v_base + 2u);

        if (!visible_quad) {
            prims[t_idx].cull = true;
            return;
        }

        float3x3 m3 = float3x3(
            model[0][0], model[0][1], model[0][2],
            model[1][0], model[1][1], model[1][2],
            model[2][0], model[2][1], model[2][2]
        );
        float3x3 to_local = invert3x3(m3);
        float3 m_trans = float3(model[0][3], model[1][3], model[2][3]);
        float3 grid_eye = (mul(to_local, -m_trans) - br.origin_size.xyz) / s;

        float4 inv0 = float4(cam.inv_view_proj[0][0], cam.inv_view_proj[1][0], cam.inv_view_proj[2][0], cam.inv_view_proj[3][0]);
        float4 inv1 = float4(cam.inv_view_proj[0][1], cam.inv_view_proj[1][1], cam.inv_view_proj[2][1], cam.inv_view_proj[3][1]);
        float4 inv3 = float4(cam.inv_view_proj[0][3], cam.inv_view_proj[1][3], cam.inv_view_proj[2][3], cam.inv_view_proj[3][3]);
        float3 rx = mul(to_local, inv0.xyz) / s;
        float3 ry = mul(to_local, inv1.xyz) / s;
        float3 rc = mul(to_local, inv3.xyz) / s;
        float2 step_ndc = 2.0 / screen_sz;
        float3 ray_x = rx * step_ndc.x;
        float3 ray_y = ry * step_ndc.y;
        float3 ray_center = rc + rx * (0.5 * step_ndc.x - 1.0) + ry * (0.5 * step_ndc.y - 1.0);

        BrickPrimOut po;
        po.grid_eye_size = float4(grid_eye, s);
        po.ray_x = ray_x;
        po.ray_y = ray_y;
        po.ray_center = ray_center;
        po.rev_occ_bounds_off = uint4(br.rev_occ_lo, br.rev_occ_hi, br.bounds_packed, br.cell_offset);
        po.vis_ids = uint4(instStableSeed(inst), job.w, packVisBrick(pc.pass_bit, 0u, slot, b_idx, 0u), 0u);
        po.depth_row = clip[2];
        po.w_row = clip[3];
        po.cells_bda_u2 = uint2(uint(asset.cells_bda & 0xFFFFFFFFull), uint(asset.cells_bda >> 32ull));
        po.cull = false;
        prims[t_idx] = po;
    }
}
