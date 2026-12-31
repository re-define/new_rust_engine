// One workgroup per bounded, opaque cluster. Rebased FP32 SetupTriangle + UE
// RasterizeTri_Adaptive (Rect for micro-triangles, analytic Scanline for wide/sliver triangles),
// WG-precomputed MVP, zero `sBehind` LDS, zero `I2F` casts in the inner pixel loop!
import core.common;
#include "geometry/soft_rast_24_8.slang"
import core.skinning;
import core.virtual_texture;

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

void rasterize<let AUDIT : bool>(uint3 groupID, uint3 gtid) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], DAG_TRI_LIMIT >> 1u);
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
    uint vcnt = min(meshletVertexCount(m), DAG_MAX_VERTICES);
    uint tcnt = min(meshletTriangleCount(m), DAG_MAX_TRIANGLES);
    uint m_voff = meshletVertexOffset(m);
    uint m_toff = meshletTriangleOffset(m);

    uint scr_w = cam.screen_and_counts.x;
    uint scr_h = cam.screen_and_counts.y;
    float2 scr_sz = float2(scr_w, scr_h);
    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, job.w, eff_mesh, eff_mat_idx, model, lod_model);
    float4x4 mvp = preciseMul4x4(cam.view_proj, model);
    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));

    // Immutable page data. Start both bounded index reads while the vertex
    // transform is still independent, keeping the original lane/triangle order.
    static_assert(DAG_MAX_TRIANGLES <= 128u, "at most two triangles per lane");
    uint* m_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint first = 0u, second = 0u;
    if (gtid.x < tcnt) first = m_tris[m_toff + gtid.x];
    if (gtid.x + 64u < tcnt) second = m_tris[m_toff + gtid.x + 64u];

    // Phase A: Transform & snap all vertices to exact 24.8 pixel grid (1/256 px).
    bool has_trample = hasClusterRvtFoliageTrample(cam, eff_mat_idx);
    for (uint i = gtid.x; i < vcnt; i += 64u) {
        uint pvi = m_voff + i;
        VertexData v = page_verts[pvi];
        float3 lp = skinnedPosition(inst, pc.skin_mats_bda, skin_bda, pvi, v.pos);
        if (has_trample) applyClusterRvtFoliageTrampleUnchecked(cam, model, v.uv.y, lp);
        float4 clip = preciseMul4(mvp, float4(lp, 1.0));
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
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    bool two_sided = (eff_mesh.mesh_flags & MESH_FLAG_BACKFACE_CULLABLE) == 0u
        || cam.cull_materials_bda == 0ull
        || (((GpuMaterial*)cam.cull_materials_bda)[eff_mat_idx].extra_slots.w & MAT_FLAG_DOUBLE_SIDED) != 0u;
    bool flip_winding = determinant((float3x3)model) < 0.0;
    uint hlod = hlodMask(inst);

    uint box = 0u, covered = 0u, lost = 0u;
    for (uint t = gtid.x; t < tcnt; t += 64u) {
        uint packed = t < 64u ? first : second;
        uint i0 = packed & 0xFFu;
        uint i1 = (packed >> 8u) & 0xFFu;
        uint i2 = (packed >> 16u) & 0xFFu;
        float z0 = sDepth[i0], z1 = sDepth[i1], z2 = sDepth[i2];
        if (min(z0, min(z1, z2)) <= 0.0) continue;

        uint vis_id = packVisDagTri(pc.pass_bit, slot | VIS_DAG_SOFT_BIT, t);
        rasterizeTri24_8<AUDIT>(
            vis64, scr_w, scr_h,
            sSubPx[i0], sSubPx[i1], sSubPx[i2],
            z0, z1, z2,
            two_sided, flip_winding, hlod, vis_id,
            box, covered, lost
        );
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
