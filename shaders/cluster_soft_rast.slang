// One workgroup per bounded, opaque cluster. Each vertex is transformed
// and rounded once, before each lane processes one or two triangles.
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

groupshared int2 sSubPx[DAG_MAX_VERTICES]; // 24.8 pixel coordinates
groupshared float  sDepth[DAG_MAX_VERTICES]; // Reverse-Z NDC depth
groupshared uint   sBehind[DAG_MAX_VERTICES];

int cross2i(int2 a,int2 b) { return a.x*b.y-a.y*b.x; }
int edgeBias(int2 v) { return v.y<0 || (v.y==0 && v.x>0) ? 0 : -1; }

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
    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;

    // Transform all vertices, including the second batch on wide meshlets.
    for (uint i = gtid.x; i < vcnt; i += 64u) {
        uint pvi = m.vertex_offset + i;
        VertexData v = ((VertexData*)(page_bda + uint64_t(hdr.vertices_off)))[pvi];
        float3 lp = skinnedPosition(inst, pc.skin_mats_bda, skin_bda, pvi, v.pos);

        float4 clip = mul(cam.view_proj, mul(model, float4(lp, 1.0)));
        if (clip.w <= 0.05) {
            sBehind[i] = 1u;
            sSubPx[i] = 0;
            sDepth[i] = 0.0;
        } else {
            float inv_w = 1.0 / clip.w;
            float3 ndc = clip.xyz * inv_w;
            sBehind[i] = 0u;
            sSubPx[i] = int2(round((ndc.xy * 0.5 + 0.5) * scr_sz * 256.0));
            sDepth[i] = ndc.z;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Phase B: UE `SetupTriangle<256, bBackFaceCull>` Fixed-Point 24.8 Subpixel Scanline Rasterizer!
    uint* m_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    bool two_sided = (eff_mesh.mesh_flags & MESH_FLAG_BACKFACE_CULLABLE) == 0u
        || cam.cull_materials_bda == 0ull
        || (((GpuMaterial*)cam.cull_materials_bda)[eff_mat_idx].extra_slots.w & MAT_FLAG_DOUBLE_SIDED) != 0u;
    // Vulkan Reverse-Z Y-flipped screen coordinates (+X right, +Y down):
    // world-space CCW front faces have `area < 0` when `det(model) > 0`, and `area > 0` when mirrored.
    bool flip_winding = determinant((float3x3)model) < 0.0;

    uint box=0, covered=0, lost=0;
    for (uint t = gtid.x; t < tcnt; t += 64u) {
        uint packed = m_tris[m.triangle_offset + t];
        uint i0 = packed & 0xFFu;
        uint i1 = (packed >> 8u) & 0xFFu;
        uint i2 = (packed >> 16u) & 0xFFu;
        if ((sBehind[i0] | sBehind[i1] | sBehind[i2]) != 0u) continue;

        int2 v0 = sSubPx[i0], v1 = sSubPx[i1], v2 = sSubPx[i2];
        // GeometryTuning bounds each projected component and checks the
        // i32 cross product at compile time. Use differences only so the
        // viewport origin does not enter the product. Keep all 16 fractional bits.
        int2 a = v1-v0, b = v2-v0;
        int area = a.x*b.y-a.y*b.x;
        if (area==0) continue;
        if (!two_sided && (flip_winding ? (area < 0) : (area > 0))) continue;

        // Intersect the pixel-center bounding box with the viewport.
        int min_x = max((min(v0.x, min(v1.x, v2.x)) + 127) >> 8, 0);
        int max_x = min((max(v0.x, max(v1.x, v2.x)) - 128) >> 8, int(scr_w) - 1);
        int min_y = max((min(v0.y, min(v1.y, v2.y)) + 127) >> 8, 0);
        int max_y = min((max(v0.y, max(v1.y, v2.y)) - 128) >> 8, int(scr_h) - 1);
        if (min_x > max_x || min_y > max_y) continue;

        int winding = area>0 ? 1 : -1;
        int2 e0 = (v2-v1)*winding, e1 = -b*winding, e2 = a*winding;
        int2 p = int2(min_x,min_y)*256+128;
        if (AUDIT) box+=uint((max_x-min_x+1)*(max_y-min_y+1));
        int3 row = int3(cross2i(e0,p-v1),cross2i(e1,p-v2),cross2i(e2,p-v0));
        int3 dx = -int3(e0.y,e1.y,e2.y)*256;
        int3 dy = int3(e0.x,e1.x,e2.x)*256;
        int3 bias = int3(edgeBias(e0),edgeBias(e1),edgeBias(e2));
        float z2 = sDepth[i2];
        float2 dz = (float2(sDepth[i0],sDepth[i1])-z2)/float(abs(area));
        uint vis_id = packVisDagTri(pc.pass_bit,slot | VIS_DAG_SOFT_BIT,t);
        for (int py=min_y; py<=max_y; ++py) {
            int3 c=row;
            uint offset = uint(py)*scr_w;
            for (int px=min_x; px<=max_x; ++px) {
                // Only the coverage test includes the top-left tie breaker.
                if (all(c+bias>=0)) {
                    // Accumulate the two small offsets first. Keep the same
                    // single rounding against z2 in both depth-writing kernels.
                    float delta=fma(float(c.x),dz.x,float(c.y)*dz.y);
                    float depth=z2+delta;
                    if (depth>0.0 && depth<=1.0 && hlodCovers(hlodMask(inst),uint2(px,py))) {
                        bool rejected=submitVisibility<AUDIT>(vis64,offset+uint(px),packVis64(depth,vis_id));
                        if (AUDIT) {
                            ++covered;
                            lost+=uint(rejected);
                        }
                    }
                }
                c+=dx;
            }
            row+=dy;
        }
    }
    if (AUDIT) {
        uint64_t fb=((GpuVisFrameDesc*)cam.vis_frame_bda)->feedback_bda;
        auditSum(fb,FB_AUDIT_SW_TRIS,gtid.x==0u ? tcnt : 0u);
        auditSum(fb,FB_AUDIT_SW_BOX,box);
        auditSum(fb,FB_AUDIT_SW_COVERED,covered);
        auditSum(fb,FB_AUDIT_SW_LOST,lost);
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    rasterize<false>(groupID,gtid);
}
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_audit(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    rasterize<true>(groupID,gtid);
}
