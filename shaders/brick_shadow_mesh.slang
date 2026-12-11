// Stage 4B (UE 5.7+ VSM Nanite Voxels): Far-Cascade `4×4×4` Sparse Voxel Brick Shadow Mesh Shader!
// (`brick_shadow_mesh.slang`) — Upgraded to `ReverseBrickBits` + 12-bone Foliage Skinning!
import common;

struct BrickShadowPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t shadow_bricks_bda;
    uint64_t cluster_args_bda;
    uint count_word_idx;
    uint shadow_res;
};

[[vk::push_constant]] ConstantBuffer<BrickShadowPush> pc;

struct BrickShadowVert {
    float4 position : SV_Position;
};

struct BrickShadowPrim {
    [[vk::location(0)]] nointerpolation float3 orig_00 : LOC0;
    [[vk::location(1)]] nointerpolation float3 orig_x : LOC1;
    [[vk::location(2)]] nointerpolation float3 orig_y : LOC2;
    [[vk::location(3)]] nointerpolation float3 ray_dir : LOC3;
    [[vk::location(4)]] nointerpolation uint4 rev_occ_bounds : LOC4; // x: rev_occ_lo, y: rev_occ_hi, z: bounds
    [[vk::location(5)]] nointerpolation float4 depth_row : LOC5;
    bool cull : SV_CullPrimitive;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices BrickShadowVert verts[32],
    out indices uint3 tris[16],
    out primitives BrickShadowPrim prims[16]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], 262144u);
    bool valid = slot < total;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4 job = uint4(0u, 0u, 0u, 0u);
    uint bricks = 0u;
    GpuDrawInstance inst;
    uint64_t page_bda = 0ull;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;

    if (valid) {
        job = ((uint4*)pc.shadow_bricks_bda)[slot];
        inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
        fetchPagedCluster(cam, job.y, page_bda, hdr, m);
        uint rem = (m.vertex_count > job.z) ? (m.vertex_count - job.z) : 0u;
        bricks = min(rem, 8u);
    }

    SetMeshOutputCounts(bricks * 4u, bricks * 2u);
    if (!valid || bricks == 0u) return;

    uint b_idx = gtid.x / 4u;
    uint lane = gtid.x % 4u;
    if (b_idx >= bricks) return;

    GpuVoxelBrick br = ((GpuVoxelBrick*)(page_bda + uint64_t(hdr.bricks_off)))[m.vertex_offset + job.z + b_idx];

    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, job.w, eff_mesh, eff_mat_idx, model, lod_model);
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
    uint cascade = pc.shadow_res >> 16u;
    uint res_u = pc.shadow_res & 0xFFFFu;
    float4x4 svp = (cascade == 0u) ? cam.shadow_view_proj : cam.shadow_view_proj_far;
    float4x4 clip = mul(svp, mul(model, grid_mat));

    uint3 lo = (uint3(br.bounds_packed) >> uint3(0u, 2u, 4u)) & 3u;
    uint3 hi = ((uint3(br.bounds_packed) >> uint3(6u, 8u, 10u)) & 3u) + 1u;
    float res = float(res_u);
    float2 sz = float2(res, res);

    float2 px_lo = sz;
    float2 px_hi = float2(0.0, 0.0);
    float nearest_z = 0.0;
    [unroll]
    for (uint k = 0u; k < 8u; ++k) {
        float3 gp = float3(
            (k & 1u) != 0u ? float(hi.x) : float(lo.x),
            (k & 2u) != 0u ? float(hi.y) : float(lo.y),
            (k & 4u) != 0u ? float(hi.z) : float(lo.z)
        );
        float4 c = mul(clip, float4(gp, 1.0));
        float2 px = (c.xy * 0.5 + 0.5) * sz;
        px_lo = min(px_lo, px);
        px_hi = max(px_hi, px);
        nearest_z = max(nearest_z, saturate(c.z));
    }
    px_lo = clamp(floor(px_lo) - 0.5, float2(0.0, 0.0), sz);
    px_hi = clamp(ceil(px_hi) + 0.5, float2(0.0, 0.0), sz);
    bool visible_quad = (px_hi.x > px_lo.x) && (px_hi.y > px_lo.y) && (nearest_z > 0.0);

    float2 corner_px = float2(
        (lane & 1u) != 0u ? px_hi.x : px_lo.x,
        (lane & 2u) != 0u ? px_hi.y : px_lo.y
    );
    float2 corner_ndc = (corner_px / sz) * 2.0 - 1.0;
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

        float3x3 A = float3x3(
            clip[0][0], clip[0][1], clip[0][2],
            clip[1][0], clip[1][1], clip[1][2],
            clip[2][0], clip[2][1], clip[2][2]
        );
        float3 t_vec = float3(clip[0][3], clip[1][3], clip[2][3]);
        float3x3 A_inv = invert3x3(A);
        float step_n = 2.0 / res;

        BrickShadowPrim po;
        po.orig_00 = mul(A_inv, float3(-1.0 + 0.5 * step_n, -1.0 + 0.5 * step_n, 1.0) - t_vec);
        po.orig_x  = mul(A_inv, float3(step_n, 0.0, 0.0));
        po.orig_y  = mul(A_inv, float3(0.0, step_n, 0.0));
        po.ray_dir = normalize(mul(A_inv, float3(0.0, 0.0, -1.0)));
        po.rev_occ_bounds = uint4(br.rev_occ_lo, br.rev_occ_hi, br.bounds_packed, 0u);
        po.depth_row = clip[2];
        po.cull = false;
        prims[t_idx] = po;
    }
}
