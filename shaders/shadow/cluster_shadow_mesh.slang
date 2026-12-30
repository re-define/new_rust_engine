// Stage 4: Hardware `VK_EXT_mesh_shader` Position-Only Coarse-LOD Shadow Caster (`cluster_shadow_mesh.slang`).
// Consumes slim 24-byte `VertexData` + 8-byte `GpuSkinVertex` + 96-byte `GpuDrawInstance`!
import core.common;
import core.skinning;

struct ClusterShadowPush {
    VsmRaster raster;
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t shadow_clusters_bda; // uint2[] packed by packTriangleJob
    uint64_t cluster_args_bda;
    uint count_word_idx;
    uint capacity;
};

[[vk::push_constant]] ConstantBuffer<ClusterShadowPush> pc;

struct ShadowVertOut {
    float4 position : SV_Position;
    [[vk::location(0)]] nointerpolation uint view : LOC0;
    [[vk::location(1)]] nointerpolation uint material : LOC1;
    [[vk::location(2)]] float2 uv : LOC2;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices ShadowVertOut verts[DAG_MAX_VERTICES],
    out indices uint3 tris[DAG_MAX_TRIANGLES]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], pc.capacity);
    bool valid = slot < total;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4 job = uint4(0u, 0u, 0u, 0u);
    uint vcnt = 0u;
    uint tcnt = 0u;
    GpuDrawInstance inst;
    uint64_t page_bda = 0ull;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;

    if (valid) {
        job = unpackTriangleJob(((uint2*)pc.shadow_clusters_bda)[slot]);
        inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
        fetchPagedCluster(cam, job.y, page_bda, hdr, m);
        vcnt = min(meshletVertexCount(m), DAG_MAX_VERTICES);
        tcnt = min(meshletTriangleCount(m), DAG_MAX_TRIANGLES);
    }

    SetMeshOutputCounts(vcnt, tcnt);
    if (!valid || vcnt == 0u || tcnt == 0u) return;

    GpuMeshTableEntry eff_mesh;
    uint eff_mat_idx;
    float4x4 model;
    float4x4 lod_model;
    resolveAssemblyEffective(cam, inst, pc.skin_mats_bda, job.w, eff_mesh, eff_mat_idx, model, lod_model);
    uint level = job.z;
    float4x4 svp = cam.shadow_view_proj_far;
    if (pc.raster.frame != 0) svp = vsmProjection(cam, *(GpuVsmFrame*)pc.raster.frame, level);
    // Pre-multiply shadow MVP once per meshlet (halves per-vertex mat4 multiplies!).
    float4x4 shadow_mvp = mul(svp, model);
    uint view_bits = level | (vsmDynamic(inst) ? VSM_DYNAMIC : 0u);
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
    uint* page_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint m_voff = meshletVertexOffset(m);
    uint m_toff = meshletTriangleOffset(m);

    for (uint i = gtid.x; i < vcnt; i += 32u) {
        uint pvi = m_voff + i;
        VertexData v = page_verts[pvi];
        float3 local_pos = skinnedPosition(inst, pc.skin_mats_bda, skin_bda, pvi, v.pos);
        verts[i].position = mul(shadow_mvp, float4(local_pos, 1.0));
        verts[i].material = eff_mat_idx;
        verts[i].uv = v.uv;
        verts[i].view = view_bits;
    }

    for (uint t = gtid.x; t < tcnt; t += 32u) {
        uint packed = page_tris[m_toff + t];
        tris[t] = uint3(packed & 0xFFu, (packed >> 8u) & 0xFFu, (packed >> 16u) & 0xFFu);
    }
}
