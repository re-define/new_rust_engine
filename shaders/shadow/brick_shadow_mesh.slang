// Rasterize up to 16 skinned voxel bricks for a VSM level or the far cascade.
import core.common;
import core.skinning;

struct BrickShadowPush {
    VsmRaster raster;
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t shadow_bricks_bda;
    uint64_t cluster_args_bda;
    uint count_word_idx;
    uint capacity;
    uint _pad;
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

groupshared float4 sBrickRect[SHADOW_BRICKS_PER_JOB]; // (ndc_x0, ndc_x1, ndc_y0, ndc_y1)
groupshared float  sBrickZ[SHADOW_BRICKS_PER_JOB];
groupshared BrickShadowPrim sBrickPrim[SHADOW_BRICKS_PER_JOB];

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices BrickShadowVert verts[SHADOW_BRICKS_PER_JOB * 4],
    out indices uint3 tris[SHADOW_BRICKS_PER_JOB * 2],
    out primitives BrickShadowPrim prims[SHADOW_BRICKS_PER_JOB * 2]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], pc.capacity);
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
        uint first = job.z & 0xffffu;
        uint m_vcnt = meshletVertexCount(m);
        uint rem = (m_vcnt > first) ? (m_vcnt - first) : 0u;
        bricks = min(rem, SHADOW_BRICKS_PER_JOB);
    }

    SetMeshOutputCounts(bricks * 4u, bricks * 2u);
    if (!valid || bricks == 0u) return;

    uint b_idx = gtid.x >> 1u;
    uint lane = gtid.x & 1u;

    // Compute per-brick skinning, AABB projection, and inverse shadow ray matrix ONCE on `lane == 0`
    // and broadcast to `lane == 1` via LDS (cuts brick setup ALU & `invert3x3` in half!).
    if (lane == 0u && b_idx < bricks) {
        GpuVoxelBrick br = ((GpuVoxelBrick*)(page_bda + uint64_t(hdr.bricks_off)))[meshletVertexOffset(m) + (job.z & 0xffffu) + b_idx];

        float4x4 model;
        float4x4 grid_to_world = brickGridToWorld(cam, inst, pc.skin_mats_bda, job.w, br, model);
        uint level = job.z >> 16u;
        uint res_u = pc.shadow_res & 0xFFFFu;
        float4x4 svp = cam.shadow_view_proj_far;
        if (pc.raster.frame != 0) svp = vsmProjection(cam, *(GpuVsmFrame*)pc.raster.frame, level);
        float4x4 clip = mul(svp, grid_to_world);

        uint b_packed = brickBoundsPacked(br);
        uint3 lo = (uint3(b_packed) >> uint3(0u, 2u, 4u)) & 3u;
        uint3 hi = ((uint3(b_packed) >> uint3(6u, 8u, 10u)) & 3u) + 1u;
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

        float inv_res2 = 2.0 / res;
        sBrickRect[b_idx] = float4(
            px_lo.x * inv_res2 - 1.0,
            px_hi.x * inv_res2 - 1.0,
            px_lo.y * inv_res2 - 1.0,
            px_hi.y * inv_res2 - 1.0
        );
        sBrickZ[b_idx] = nearest_z;

        BrickShadowPrim po = (BrickShadowPrim)0;
        if (!visible_quad) {
            po.cull = true;
        } else {
            // Invert `svp` (orthographic with orthogonal rows) and `grid_to_world` separately to avoid
            // composite determinant underflow (`det(svp) * voxel_size^3 <= 1e-10`) on mid/far VSM cascades.
            float3 r0 = float3(svp[0][0], svp[0][1], svp[0][2]);
            float3 r1 = float3(svp[1][0], svp[1][1], svp[1][2]);
            float3 r2 = float3(svp[2][0], svp[2][1], svp[2][2]);
            float3 c0 = r0 / max(dot(r0, r0), 1e-20);
            float3 c1 = r1 / max(dot(r1, r1), 1e-20);
            float3 c2 = r2 / max(dot(r2, r2), 1e-20);
            float3x3 svp_inv = float3x3(
                c0.x, c1.x, c2.x,
                c0.y, c1.y, c2.y,
                c0.z, c1.z, c2.z
            );
            float inv_vs = 1.0 / max(br.origin_size.w, 1e-5);
            float3x3 grid_inv = invert3x3((float3x3)model) * inv_vs;
            float3x3 A_inv = mul(grid_inv, svp_inv);
            float3 t_vec = float3(clip[0][3], clip[1][3], clip[2][3]);

            po.orig_00 = mul(A_inv, float3(-1.0 + 0.5 * inv_res2, -1.0 + 0.5 * inv_res2, 1.0) - t_vec);
            po.orig_x  = mul(A_inv, float3(inv_res2, 0.0, 0.0));
            po.orig_y  = mul(A_inv, float3(0.0, inv_res2, 0.0));
            float3 rdir = mul(A_inv, float3(0.0, 0.0, -1.0));
            float rlen2 = dot(rdir, rdir);
            po.ray_dir = (rlen2 > 1e-20) ? (rdir * rsqrt(rlen2)) : float3(0.0, 0.0, -1.0);
            po.rev_occ_bounds = uint4(br.rev_occ_lo, br.rev_occ_hi, b_packed, level | (vsmDynamic(inst) ? VSM_DYNAMIC : 0u));
            po.depth_row = clip[2];
            po.cull = false;
        }
        sBrickPrim[b_idx] = po;
    }
    GroupMemoryBarrierWithGroupSync();

    if (b_idx >= bricks) return;

    // Two lanes per brick. Each emits one vertical edge and one triangle.
    float4 rect = sBrickRect[b_idx];
    float z = sBrickZ[b_idx];
    float x = (lane == 0u) ? rect.x : rect.y;
    uint v_base = b_idx * 4u;
    verts[v_base + lane].position = float4(x, rect.z, z, 1.0);
    verts[v_base + lane + 2u].position = float4(x, rect.w, z, 1.0);

    uint t_idx = b_idx * 2u + lane;
    tris[t_idx] = (lane == 0u)
        ? uint3(v_base + 0u, v_base + 1u, v_base + 3u)
        : uint3(v_base + 0u, v_base + 3u, v_base + 2u);
    prims[t_idx] = sBrickPrim[b_idx];
}
