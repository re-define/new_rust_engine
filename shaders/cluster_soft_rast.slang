// One workgroup per bounded, opaque cluster. Rebased FP32 SetupTriangle + UE
// RasterizeTri_Adaptive (Rect for micro-triangles, analytic Scanline for wide/sliver triangles),
// WG-precomputed MVP, zero `sBehind` LDS, zero `I2F` casts in the inner pixel loop!
import common;
#include "raster_work.slang"
import skinning;

struct SoftTriPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t soft_tri_jobs_bda; // uint2[] packed by packTriangleJob
    uint64_t vis64_bda;
    uint64_t cluster_args_bda;
    uint count_word_idx;        // 95 = pass1, 99 = pass2
    uint pass_bit;              // 0 = pass1, 1 = pass2
};

[[vk::push_constant]] ConstantBuffer<SoftTriPush> pc;

// Subpixel-snapped (exact 1/256 px) screen coordinates + Reverse-Z depth (`<= 0` marks clipped).
groupshared float2 sSubPx[DAG_MAX_VERTICES];
groupshared float  sDepth[DAG_MAX_VERTICES];

float edgeBiasF(float2 e) {
    return (e.y < 0.0 || (e.y == 0.0 && e.x > 0.0)) ? 0.0 : (-1.0 / 65536.0);
}

void rasterize<let AUDIT : bool>(uint3 groupID, uint3 gtid) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], DAG_TRI_LIMIT);
    if (slot >= total) return;

    uint4 job = unpackTriangleJob(((uint2*)pc.soft_tri_jobs_bda)[slot]);
    uint inst_idx = job.x;
    uint meshlet_idx = job.y;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    uint64_t page_bda;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;
    fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);
    uint vcnt = min(m.vertex_count, DAG_MAX_VERTICES);
    uint tcnt = min(m.triangle_count, DAG_MAX_TRIANGLES);

    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 scr_sz = float2(scr_w, scr_h);
    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, job.w, eff_mesh, eff_mat_idx, model, lod_model);
    // Pre-multiply MVP ONCE per workgroup (eliminates 64-128x double mat4 multiply!).
    float4x4 mvp = mul(cam.view_proj, model);
    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));

    // Phase A: Transform & snap all vertices to exact 24.8 pixel grid (1/256 px).
    for (uint i = gtid.x; i < vcnt; i += 64u) {
        uint pvi = m.vertex_offset + i;
        float3 lp = skinnedPosition(inst, pc.skin_mats_bda, skin_bda, pvi, page_verts[pvi].pos);
        float4 clip = mul(mvp, float4(lp, 1.0));
        if (clip.w <= 0.05) {
            sSubPx[i] = float2(0.0, 0.0);
            sDepth[i] = -1.0;
        } else {
            float inv_w = rcp(clip.w);
            float2 px = (clip.xy * (0.5 * inv_w) + 0.5) * scr_sz;
            sSubPx[i] = round(px * 256.0) * (1.0 / 256.0);
            sDepth[i] = clip.z * inv_w;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Phase B: UE `SetupTriangle<256>` Rebased FP32 + `RasterizeTri_Adaptive` (Rect / Scanline)!
    uint* m_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    bool two_sided = (eff_mesh.mesh_flags & MESH_FLAG_BACKFACE_CULLABLE) == 0u
        || cam.cull_materials_bda == 0ull
        || (((GpuMaterial*)cam.cull_materials_bda)[eff_mat_idx].extra_slots.w & MAT_FLAG_DOUBLE_SIDED) != 0u;
    bool flip_winding = determinant((float3x3)model) < 0.0;
    uint hlod = hlodMask(inst);

    uint box = 0u, covered = 0u, lost = 0u;
    for (uint t = gtid.x; t < tcnt; t += 64u) {
        uint packed = m_tris[m.triangle_offset + t];
        uint i0 = packed & 0xFFu;
        uint i1 = (packed >> 8u) & 0xFFu;
        uint i2 = (packed >> 16u) & 0xFFu;
        float z0 = sDepth[i0], z1 = sDepth[i1], z2 = sDepth[i2];
        if (min(z0, min(z1, z2)) <= 0.0) continue;

        float2 v0 = sSubPx[i0], v1 = sSubPx[i1], v2 = sSubPx[i2];
        float2 a = v1 - v0;
        float2 b = v2 - v0;
        float area = a.x * b.y - a.y * b.x;
        if (area == 0.0) continue;
        if (!two_sided && (flip_winding ? (area < 0.0) : (area > 0.0))) continue;

        int min_x = max(int(ceil(min(v0.x, min(v1.x, v2.x)) - 0.5)), 0);
        int max_x = min(int(floor(max(v0.x, max(v1.x, v2.x)) - 0.5)), int(scr_w) - 1);
        int min_y = max(int(ceil(min(v0.y, min(v1.y, v2.y)) - 0.5)), 0);
        int max_y = min(int(floor(max(v0.y, max(v1.y, v2.y)) - 0.5)), int(scr_h) - 1);
        if (min_x > max_x || min_y > max_y) continue;

        float winding = (area > 0.0) ? 1.0 : -1.0;
        float2 e0 = (v2 - v1) * winding;
        float2 e1 = -b * winding;
        float2 e2 = a * winding;

        // Rebase vertex coordinates to pixel center `(min_x + 0.5, min_y + 0.5)`.
        float2 origin = float2(float(min_x), float(min_y)) + 0.5;
        float2 r0 = origin - v0;
        float2 r1 = origin - v1;
        float2 r2 = origin - v2;
        if (AUDIT) box += uint((max_x - min_x + 1) * (max_y - min_y + 1));

        float3 bias = float3(edgeBiasF(e0), edgeBiasF(e1), edgeBiasF(e2));
        float3 row = float3(
            e0.x * r1.y - e0.y * r1.x,
            e1.x * r2.y - e1.y * r2.x,
            e2.x * r0.y - e2.y * r0.x
        ) + bias;
        float3 dx = -float3(e0.y, e1.y, e2.y);
        float3 dy =  float3(e0.x, e1.x, e2.x);
        float inv_area = rcp(abs(area));
        float2 dz = (float2(z0, z1) - z2) * inv_area;
        uint vis_id = packVisDagTri(pc.pass_bit, slot | VIS_DAG_SOFT_BIT, t);
        int span_x = max_x - min_x;

        if (span_x > 4) {
            // UE `RasterizeTri_Scanline`: skip empty bounding-box pixels on wide/diagonal slivers!
            float3 inv_dx = float3(
                (dx.x != 0.0) ? rcp(dx.x) : 0.0,
                (dx.y != 0.0) ? rcp(dx.y) : 0.0,
                (dx.z != 0.0) ? rcp(dx.z) : 0.0
            );
            for (int py = min_y; py <= max_y; ++py) {
                int x_lo = 0;
                int x_hi = span_x;
                bool empty = false;
                [unroll]
                for (int j = 0; j < 3; ++j) {
                    if (dx[j] > 0.0) {
                        x_lo = max(x_lo, int(ceil(-row[j] * inv_dx[j])) - 1);
                    } else if (dx[j] < 0.0) {
                        x_hi = min(x_hi, int(floor(-row[j] * inv_dx[j])) + 1);
                    } else if (row[j] < 0.0) {
                        empty = true;
                    }
                }
                if (!empty && x_lo <= x_hi) {
                    float3 c = row + dx * float(x_lo);
                    uint offset = uint(py) * scr_w;
                    for (int lx = x_lo; lx <= x_hi; ++lx) {
                        if (all(c >= 0.0)) {
                            float depth = z2 + fma(c.x, dz.x, c.y * dz.y);
                            int px = min_x + lx;
                            if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(px, py))) {
                                bool rejected = submitVisibility<AUDIT>(vis64, offset + uint(px), packVis64(depth, vis_id));
                                if (AUDIT) {
                                    ++covered;
                                    lost += uint(rejected);
                                }
                            }
                        }
                        c += dx;
                    }
                }
                row += dy;
            }
        } else {
            // UE `RasterizeTri_Rect`: tight inner loop for micro-triangles (`span_x <= 4`)!
            for (int py = min_y; py <= max_y; ++py) {
                float3 c = row;
                uint offset = uint(py) * scr_w;
                for (int px = min_x; px <= max_x; ++px) {
                    if (all(c >= 0.0)) {
                        float depth = z2 + fma(c.x, dz.x, c.y * dz.y);
                        if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(px, py))) {
                            bool rejected = submitVisibility<AUDIT>(vis64, offset + uint(px), packVis64(depth, vis_id));
                            if (AUDIT) {
                                ++covered;
                                lost += uint(rejected);
                            }
                        }
                    }
                    c += dx;
                }
                row += dy;
            }
        }
    }
    if (AUDIT) {
        uint64_t fb = ((GpuVisFrameDesc*)cam.vis_frame_bda)->feedback_bda;
        auditSum(fb, FB_AUDIT_SW_TRIS, gtid.x == 0u ? tcnt : 0u);
        auditSum(fb, FB_AUDIT_SW_BOX, box);
        auditSum(fb, FB_AUDIT_SW_COVERED, covered);
        auditSum(fb, FB_AUDIT_SW_LOST, lost);
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    rasterize<false>(groupID, gtid);
}
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_audit(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    rasterize<true>(groupID, gtid);
}
