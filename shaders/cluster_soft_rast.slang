// Official UE 5.7+ Compute Software Micro-Triangle Rasterizer (`cluster_soft_rast.slang`).
// Ported from UE `NaniteRasterizer.usf::MicropolyRasterize` + `SetupTriangle<256>` / `RasterizeTri_Rect`:
// - Dispatched 1 Workgroup (`[numthreads(64, 1, 1)]`) per visible micro-triangle DAG cluster (`<= 24 px`).
// - Phase A: All 64 threads cooperatively load, skin, and project the cluster's `<= 64` unique vertices
//   into shared memory (`sScreenXY[64]`, `sDepth[64]`).
// - Phase B: Each thread rasterizes `1..2` triangles (`t = gtid.x; t < tcnt; t += 64`) using exact
//   24.8 fixed-point subpixel top-left edge equations (zero cracks, zero 2×2 HW quad helper waste!)
//   writing `InterlockedMax(vis64[flat_px], packVis64(depth, vis_id))` directly into `vis64_buf`!
import common;

struct SoftTriPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t soft_tri_jobs_bda; // uint4[]: (inst_idx, meshlet_idx, packed_fade, 0)
    uint64_t vis64_bda;
    uint64_t cluster_args_bda;
    uint count_word_idx;        // 95 = pass1, 99 = pass2
    uint pass_bit;              // 0 = pass1, 1 = pass2
};

[[vk::push_constant]] ConstantBuffer<SoftTriPush> pc;

groupshared float2 sSubPx[64]; // Screen-space pixel coordinates (0..W, 0..H)
groupshared float  sDepth[64]; // Reverse-Z NDC depth
groupshared uint   sBehind[64];

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint slot = groupID.x;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], 524288u);
    if (slot >= total) return;

    uint4 job = ((uint4*)pc.soft_tri_jobs_bda)[slot];
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;
    uint packed_fade = job.z;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    if (mesh.cluster_asset_bda == 0) return;

    GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
    GpuMeshlet m = ((GpuMeshlet*)asset.meshlets_bda)[meshlet_idx];
    uint vcnt = min(m.vertex_count, 64u);
    uint tcnt = min(m.triangle_count, 124u);

    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 scr_sz = float2(scr_w, scr_h);
    float4x4 model = instModelRel(inst, cam);
    uint skin_cnt = instSkinCount(inst);

    // Phase A: Cooperative 64-thread vertex transform into shared memory (1 vert / lane!)
    if (gtid.x < vcnt) {
        uint gvi = ((uint*)asset.meshlet_verts_bda)[m.vertex_offset + gtid.x];
        VertexData v = ((VertexData*)asset.vertices_bda)[gvi];
        float3 lp = v.pos;

        if (inst.skin_offset != 0xFFFFFFFFu && pc.skin_mats_bda != 0 && skin_cnt > 0u && mesh.skin_verts_bda != 0) {
            uint4 j;
            float4 w;
            unpackSkinVertex(mesh.skin_verts_bda, gvi, j, w);
            float wsum = w.x + w.y + w.z + w.w;
            if (wsum > 1e-4) {
                w /= wsum;
                j = min(j, uint4(skin_cnt - 1u));
                float4x4* skins = (float4x4*)pc.skin_mats_bda;
                float4x4 sm = skins[inst.skin_offset + j.x] * w.x
                            + skins[inst.skin_offset + j.y] * w.y
                            + skins[inst.skin_offset + j.z] * w.z
                            + skins[inst.skin_offset + j.w] * w.w;
                lp = mul(sm, float4(v.pos, 1.0)).xyz;
            }
        }

        float4 clip = mul(cam.view_proj, mul(model, float4(lp, 1.0)));
        if (clip.w <= 0.05) {
            sBehind[gtid.x] = 1u;
            sSubPx[gtid.x] = float2(0.0, 0.0);
            sDepth[gtid.x] = 0.0;
        } else {
            float inv_w = 1.0 / clip.w;
            float3 ndc = clip.xyz * inv_w;
            sBehind[gtid.x] = 0u;
            sSubPx[gtid.x] = (ndc.xy * 0.5 + 0.5) * scr_sz;
            sDepth[gtid.x] = ndc.z;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Phase B: UE `SetupTriangle<256>` Fixed-Point 24.8 Subpixel Scanline Rasterizer!
    uint* m_tris = (uint*)asset.meshlet_tris_bda;
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    const float SUBPIXEL_SCALE = 256.0;

    for (uint t = gtid.x; t < tcnt; t += 64u) {
        uint packed = m_tris[m.triangle_offset + t];
        uint i0 = packed & 0xFFu;
        uint i1 = (packed >> 8u) & 0xFFu;
        uint i2 = (packed >> 16u) & 0xFFu;
        if ((sBehind[i0] | sBehind[i1] | sBehind[i2]) != 0u) continue;

        float2 p0 = sSubPx[i0];
        float2 p1 = sSubPx[i1];
        float2 p2 = sSubPx[i2];
        float z0 = sDepth[i0];
        float z1 = sDepth[i1];
        float z2 = sDepth[i2];

        // Quantize to 24.8 subpixel grid (`SubpixelSamples = 256`) for watertight shared edges!
        int2 v0 = int2(round(p0 * SUBPIXEL_SCALE));
        int2 v1 = int2(round(p1 * SUBPIXEL_SCALE));
        int2 v2 = int2(round(p2 * SUBPIXEL_SCALE));

        int2 e01 = v1 - v0;
        int2 e12 = v2 - v1;
        int2 e20 = v0 - v2;

        // Signed 2x area in 16.16 fixed point (double-sided support: flip winding if negative!)
        float area2 = float(e01.x) * float(v2.y - v0.y) - float(e01.y) * float(v2.x - v0.x);
        if (abs(area2) < 1.0) continue; // Degenerate zero-area sliver
        if (area2 < 0.0) {
            int2 tmp_v = v1; v1 = v2; v2 = tmp_v;
            float tmp_z = z1; z1 = z2; z2 = tmp_z;
            e01 = v1 - v0;
            e12 = v2 - v1;
            e20 = v0 - v2;
            area2 = -area2;
        }

        // Tight pixel bounding box clamped to screen & capped at 64×64 safety bound (prevents long branch drops!)
        int min_x = max((min(v0.x, min(v1.x, v2.x)) + 127) >> 8, 0);
        int max_x = min((max(v0.x, max(v1.x, v2.x)) - 128) >> 8, int(scr_w) - 1);
        int min_y = max((min(v0.y, min(v1.y, v2.y)) + 127) >> 8, 0);
        int max_y = min((max(v0.y, max(v1.y, v2.y)) - 128) >> 8, int(scr_h) - 1);
        if (min_x > max_x || min_y > max_y) continue;
        if ((max_x - min_x) > 64 || (max_y - min_y) > 64) continue;

        // Top-left fill convention bias (prevents double-shading shared edges!)
        int bias0 = (e12.y < 0 || (e12.y == 0 && e12.x > 0)) ? 0 : -1;
        int bias1 = (e20.y < 0 || (e20.y == 0 && e20.x > 0)) ? 0 : -1;
        int bias2 = (e01.y < 0 || (e01.y == 0 && e01.x > 0)) ? 0 : -1;

        // Evaluate edge functions at top-left pixel center `(min_x + 0.5, min_y + 0.5)` in 24.8!
        int2 start_p = int2((min_x << 8) + 128, (min_y << 8) + 128);
        int64_t row_c0 = (int64_t(e12.x) * int64_t(start_p.y - v1.y) - int64_t(e12.y) * int64_t(start_p.x - v1.x) + int64_t(bias0)) >> 8;
        int64_t row_c1 = (int64_t(e20.x) * int64_t(start_p.y - v2.y) - int64_t(e20.y) * int64_t(start_p.x - v2.x) + int64_t(bias1)) >> 8;
        int64_t row_c2 = (int64_t(e01.x) * int64_t(start_p.y - v0.y) - int64_t(e01.y) * int64_t(start_p.x - v0.x) + int64_t(bias2)) >> 8;

        int64_t dx0 = -int64_t(e12.y);
        int64_t dx1 = -int64_t(e20.y);
        int64_t dx2 = -int64_t(e01.y);
        int64_t dy0 =  int64_t(e12.x);
        int64_t dy1 =  int64_t(e20.x);
        int64_t dy2 =  int64_t(e01.x);

        float inv_area = 256.0 / area2;
        uint vis_id = packVisDagTri(pc.pass_bit, slot | VIS_DAG_SOFT_BIT, t);

        uint stable_seed = instStableSeed(inst);
        for (int py = min_y; py <= max_y; ++py) {
            int64_t c0 = row_c0;
            int64_t c1 = row_c1;
            int64_t c2 = row_c2;
            uint row_off = uint(py) * scr_w;
            for (int px = min_x; px <= max_x; ++px) {
                if ((c0 | c1 | c2) >= 0ll) {
                    if (packed_fade == 0xFFFF0000u || coversLodDither(uint2(uint(px), uint(py)), packed_fade, stable_seed)) {
                        float b0 = float(c0) * inv_area;
                        float b1 = float(c1) * inv_area;
                        float b2 = 1.0 - b0 - b1;
                        float depth = z0 * b0 + z1 * b1 + z2 * b2;
                        if (depth > 0.0 && depth <= 1.0) {
                            InterlockedMax(vis64[row_off + uint(px)], packVis64(depth, vis_id));
                        }
                    }
                }
                c0 += dx0;
                c1 += dx1;
                c2 += dx2;
            }
            row_c0 += dy0;
            row_c1 += dy1;
            row_c2 += dy2;
        }
    }
}
