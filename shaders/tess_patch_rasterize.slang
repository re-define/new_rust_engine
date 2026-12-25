// UE6-modeled Leaf Patch Software Rasterizer (`NaniteRasterizer.usf:916-1155` `PatchRasterize`).
//
// Dispatched 1 workgroup (64 threads) per visible leaf patch from `VisiblePatches` (8-byte refs):
// 1. Loads `VisiblePatch = (QueueOffset, Pattern)` and `Encoded = SplitWorkQueue[QueueOffset]`.
// 2. Skins and caches the 3 base triangle vertices into LDS.
// 3. Evaluates all `NumVerts` domain vertices via `evaluateTessDomain()` in parallel across 64 threads,
//    snapping to exact 24.8 subpixel coordinates in LDS (`sSubPx`, `sDepth`).
// 4. Rasterizes all `NumTris` micro-triangles via 24.8 `SetupTriangle<256>` + `RasterizeTri_Adaptive`,
//    writing the exact base `(src_pass, cluster_slot | VIS_DAG_SOFT_BIT, base_tri_idx)` + displaced
//    Reverse-Z depth into `VisBuffer64` (zero `VisBuffer64` bit expansion!).
import common;
import ndag;
import skinning;
import tessellation;

struct PatchRastPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t materials_bda;
    uint64_t skin_mats_bda;
    uint64_t vt_table_bda;
    uint64_t soft_tri_p1_bda;
    uint64_t soft_tri_p2_bda;
    uint64_t split_queue_bda;
    uint64_t visible_patches_bda;
    uint64_t vis64_bda;
    uint64_t cluster_args_bda;
    uint     count_word_idx;
    uint     max_visible_patches;
};

[[vk::push_constant]] ConstantBuffer<PatchRastPush> pc;

// Up to 384 vertices per regular patch (covers all 560 patterns up to `14×14` with margin).
static const uint MAX_PATCH_LDS_VERTS = 384u;
groupshared float2 sSubPx[MAX_PATCH_LDS_VERTS];
groupshared float  sDepth[MAX_PATCH_LDS_VERTS];

// Shared per-patch decoded state initialized once by thread 0.
groupshared float3   sBasePos[3];
groupshared float3   sBaseNrm[3];
groupshared float2   sBaseUv[3];
groupshared float3   sPatchBary[3];
groupshared float4x4 sModel;
groupshared float4x4 sMvp;
groupshared uint     sMeta[8]; // [0]=mat_idx, [1]=table_off, [2]=pattern_vt, [3]=vis_id, [4]=flags_hlod, [5]=scale_bits, [6]=low_tess_bits, [7]=inv_dice_bits

float edgeBiasPatch(float2 e) {
    return (e.y < 0.0 || (e.y == 0.0 && e.x > 0.0)) ? 0.0 : (-1.0 / 65536.0);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid3 : SV_GroupThreadID) {
    uint gtid = gtid3.x;
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], pc.max_visible_patches);
    if (slot >= total) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 scr_sz = float2(scr_w, scr_h);

    if (gtid == 0u) {
        uint2 vis_ref = ((uint2*)pc.visible_patches_bda)[slot];
        uint4 encoded = ((uint4*)pc.split_queue_bda)[vis_ref.x];

        SplitPatch sp;
        sp.decode(encoded);

        TessellatedPatch tp;
        tp.initFromPattern(cam, vis_ref.y, false);

        uint64_t jobs_bda = (sp.src_pass == 0u) ? pc.soft_tri_p1_bda : pc.soft_tri_p2_bda;
        uint4 job = unpackTriangleJob(((uint2*)jobs_bda)[sp.cluster_slot]);
        uint inst_idx = job.x;
        uint meshlet_idx = job.y;

        GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
        GpuMeshTableEntry eff_mesh;
        uint eff_mat_idx;
        float4x4 model;
        float4x4 lod_model;
        resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, job.w, eff_mesh, eff_mat_idx, model, lod_model);
        GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[eff_mat_idx];

        uint64_t page_bda;
        GpuGeomPageHeader hdr;
        GpuMeshlet m;
        fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);

        uint packed_tri = ((uint*)(page_bda + uint64_t(hdr.triangles_off)))[m.triangle_offset + sp.tri_idx];
        uint3 vi = uint3(
            m.vertex_offset + (packed_tri & 0xFFu),
            m.vertex_offset + ((packed_tri >> 8u) & 0xFFu),
            m.vertex_offset + ((packed_tri >> 16u) & 0xFFu)
        );
        VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
        uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;

        [unroll]
        for (uint k = 0u; k < 3u; ++k) {
            VertexData v = page_verts[vi[k]];
            float3 lp = v.pos;
            float3 ln = unpackVertexNormal(v.oct_normal);
            uint4 sj;
            float4 sw;
            if (loadSkinWeights(inst, pc.skin_mats_bda, skin_bda, vi[k], sj, sw)) {
                float4x4 sm = blendedSkinMatrix(pc.skin_mats_bda, inst.skin_offset, sj, sw);
                lp = mul(sm, float4(v.pos, 1.0)).xyz;
                ln = normalize(mul((float3x3)sm, ln));
            }
            sBasePos[k] = lp;
            sBaseNrm[k] = ln;
            sBaseUv[k] = v.uv;
            sPatchBary[k] = sp.bary[k];
        }

        float inst_scale = extentScale(model);
        float low_tess_dist = calcDisplacementLowTessDistance(cam, mat, inst_scale);
        bool two_sided = (eff_mesh.mesh_flags & MESH_FLAG_BACKFACE_CULLABLE) == 0u
            || (mat.extra_slots.w & MAT_FLAG_DOUBLE_SIDED) != 0u;
        bool flip_winding = determinant((float3x3)model) < 0.0;
        uint hlod = hlodMask(inst);

        sModel = model;
        sMvp = mul(cam.view_proj, model);
        sMeta[0] = eff_mat_idx;
        sMeta[1] = tp.table_offset;
        sMeta[2] = tp.pattern_verts_tris;
        sMeta[3] = packVisDagTri(sp.src_pass, sp.cluster_slot | VIS_DAG_SOFT_BIT, sp.tri_idx);
        sMeta[4] = (two_sided ? 1u : 0u) | (flip_winding ? 2u : 0u) | (hlod << 8u);
        sMeta[5] = asuint(inst_scale);
        sMeta[6] = asuint(low_tess_dist);
        sMeta[7] = mat.tess_extra.z;
    }
    GroupMemoryBarrierWithGroupSync();

    TessellatedPatch tp;
    tp.table_offset = sMeta[1];
    tp.pattern_verts_tris = sMeta[2];
    uint num_verts = min(tp.getNumVerts(), MAX_PATCH_LDS_VERTS);
    uint num_tris = tp.getNumTris();

    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[sMeta[0]];
    float4x4 model = sModel;
    float4x4 mvp = sMvp;
    float inst_scale = asfloat(sMeta[5]);
    float low_tess_dist = asfloat(sMeta[6]);
    float inv_dice_rate = asfloat(sMeta[7]);

    float3 lp0 = sBasePos[0], lp1 = sBasePos[1], lp2 = sBasePos[2];
    float3 ln0 = sBaseNrm[0], ln1 = sBaseNrm[1], ln2 = sBaseNrm[2];
    float2 uv0 = sBaseUv[0],  uv1 = sBaseUv[1],  uv2 = sBaseUv[2];
    float3 pb0 = sPatchBary[0], pb1 = sPatchBary[1], pb2 = sPatchBary[2];

    // Phase A: Evaluate all displaced patch vertices in parallel into LDS.
    for (uint v = gtid; v < num_verts; v += 64u) {
        float3 local_b = tp.getVert(cam, v);
        float3 global_b = pb0 * local_b.x + pb1 * local_b.y + pb2 * local_b.z;
        float4 clip = evaluateTessDomain(
            cam, pc.vt_table_bda, mat, model, mvp,
            inst_scale, low_tess_dist, inv_dice_rate,
            lp0, lp1, lp2, ln0, ln1, ln2, uv0, uv1, uv2,
            global_b
        );
        if (clip.w <= 0.05) {
            sSubPx[v] = float2(0.0);
            sDepth[v] = -1.0;
        } else {
            float inv_w = rcp(clip.w);
            float2 px = (clip.xy * (0.5 * inv_w) + 0.5) * scr_sz;
            sSubPx[v] = round(px * 256.0) * (1.0 / 256.0);
            sDepth[v] = clip.z * inv_w;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Phase B: Rasterize all micro-triangles into `VisBuffer64`.
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    uint vis_id = sMeta[3];
    bool two_sided = (sMeta[4] & 1u) != 0u;
    bool flip_winding = (sMeta[4] & 2u) != 0u;
    uint hlod = sMeta[4] >> 8u;

    for (uint t = gtid; t < num_tris; t += 64u) {
        uint3 vi = tp.getIndexes(cam, t);
        if (max(vi.x, max(vi.y, vi.z)) >= MAX_PATCH_LDS_VERTS) continue;

        float z0 = sDepth[vi.x], z1 = sDepth[vi.y], z2 = sDepth[vi.z];
        if (min(z0, min(z1, z2)) <= 0.0) continue;

        float2 v0 = sSubPx[vi.x], v1 = sSubPx[vi.y], v2 = sSubPx[vi.z];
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

        float2 origin = float2(float(min_x), float(min_y)) + 0.5;
        float2 r0 = origin - v0;
        float2 r1 = origin - v1;
        float2 r2 = origin - v2;

        float3 bias = float3(edgeBiasPatch(e0), edgeBiasPatch(e1), edgeBiasPatch(e2));
        float3 row = float3(
            e0.x * r1.y - e0.y * r1.x,
            e1.x * r2.y - e1.y * r2.x,
            e2.x * r0.y - e2.y * r0.x
        ) + bias;
        float3 dx = -float3(e0.y, e1.y, e2.y);
        float3 dy =  float3(e0.x, e1.x, e2.x);
        float inv_area = rcp(abs(area));
        float2 dz = (float2(z0, z1) - z2) * inv_area;
        int span_x = max_x - min_x;

        if (span_x > 4) {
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
                                InterlockedMax(vis64[offset + uint(px)], packVis64(depth, vis_id));
                            }
                        }
                        c += dx;
                    }
                }
                row += dy;
            }
        } else {
            for (int py = min_y; py <= max_y; ++py) {
                float3 c = row;
                uint offset = uint(py) * scr_w;
                for (int px = min_x; px <= max_x; ++px) {
                    if (all(c >= 0.0)) {
                        float depth = z2 + fma(c.x, dz.x, c.y * dz.y);
                        if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(px, py))) {
                            InterlockedMax(vis64[offset + uint(px)], packVis64(depth, vis_id));
                        }
                    }
                    c += dx;
                }
                row += dy;
            }
        }
    }
}
