// Stage 3A: Decoupled Hardware `VK_EXT_mesh_shader` Visibility-Buffer Triangle Rasterizer (`cluster_mesh.slang`).
// Consumes slim 24-byte `VertexData` + optional 8-byte `GpuSkinVertex` side-stream + 96-byte `GpuDrawInstance`!
import core.common;
import core.skinning;
import core.virtual_texture;

struct ClusterMeshPush {
    uint64_t camera_bda;          // offset 0
    uint64_t instances_bda;       // offset 8
    uint64_t materials_bda;       // offset 16
    uint64_t skin_mats_bda;       // offset 24
    uint64_t visible_clusters_bda;// offset 32
    uint64_t vis64_bda;           // offset 40
    uint64_t vt_table_bda;        // offset 48
    uint64_t cluster_args_bda;    // offset 56
    uint count_word_idx;          // offset 64 (27 = pass1, 31 = pass2)
    uint pass_bit;                // offset 68 (0 = pass1, 1 = pass2)
};

[[vk::push_constant]] ConstantBuffer<ClusterMeshPush> pc;

struct ClusterVertOut {
    float4 clip_pos : SV_Position;
    [[vk::location(0)]] float2 uv : TEXCOORD0;
};

struct ClusterPrimOut {
    // Slang offsets `out primitives` locations by the vertex-output location count (1),
    // so `vk::location(0)` here emits SPIR-V `Location 1`, matching `vis_tri_frag.slang`!
    [[vk::location(0)]] nointerpolation uint3 vis_meta : TEXCOORD0;
};

// Slim opaque mesh-shader payload: zero UV interpolation, single `uint vis_id` at Location 0!
struct ClusterOpaqueVertOut {
    float4 clip_pos : SV_Position;
};

struct ClusterOpaquePrimOut {
    [[vk::location(0)]] nointerpolation uint vis_id : TEXCOORD0;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices ClusterVertOut verts[DAG_MAX_VERTICES],
    out indices uint3 tris[DAG_MAX_TRIANGLES],
    out primitives ClusterPrimOut prims[DAG_MAX_TRIANGLES]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint half_limit = DAG_TRI_LIMIT >> 1u;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], half_limit);
    bool valid = slot < total;
    // Coverage-tested work is stored from the back of the same triangle list.
    if (pc.count_word_idx == CARGS_HW_COVERAGE_PASS1 + 3u || pc.count_word_idx == CARGS_HW_COVERAGE_PASS2 + 3u)
        slot = DAG_TRI_LIMIT - 1u - slot;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4 job = uint4(0u, 0u, 0xFFFF0000u, 0u);
    uint vcnt = 0u;
    uint tcnt = 0u;
    GpuDrawInstance inst;
    uint64_t page_bda = 0ull;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;

    if (valid) {
        job = unpackTriangleJob(((uint2*)pc.visible_clusters_bda)[slot]);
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
    float4x4 mvp = mul(cam.view_proj, model);
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
    uint* page_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint m_voff = meshletVertexOffset(m);
    uint m_toff = meshletTriangleOffset(m);

    // Hoist RVT volume lookup and `invert3x3(model)` once per cluster when trample is active!
    bool has_trample = hasClusterRvtFoliageTrample(cam, eff_mat_idx);
    RvtTrampleContext trample_ctx = initRvtTrampleContext(cam, model, has_trample);
    for (uint i = gtid.x; i < vcnt; i += 32u) {
        uint pvi = m_voff + i;
        VertexData v = page_verts[pvi];
        float3 local_pos = skinnedPosition(inst, pc.skin_mats_bda, skin_bda, pvi, v.pos);
        if (trample_ctx.active) {
            applyClusterRvtFoliageTrampleCtx(trample_ctx, cam.camera_world_pos.xyz, model, v.uv.y, local_pos);
        }

        ClusterVertOut o;
        o.clip_pos = mul(mvp, float4(local_pos, 1.0));
        o.uv = v.uv;
        verts[i] = o;
    }

    // UE Nanite `bReverseWindingOrder`: mirrored instances (`det < 0`) swap (i1, i2) so
    // hardware `CullMode::Back` always culls true geometric backfaces.
    bool reverse_winding = determinant((float3x3)model) < 0.0;
    uint hlod = hlodMask(inst);
    for (uint t = gtid.x; t < tcnt; t += 32u) {
        uint packed = page_tris[m_toff + t];
        uint i0 = packed & 0xFFu;
        uint i1 = (packed >> 8u) & 0xFFu;
        uint i2 = (packed >> 16u) & 0xFFu;
        tris[t] = reverse_winding ? uint3(i0, i2, i1) : uint3(i0, i1, i2);
        ClusterPrimOut po;
        po.vis_meta = uint3(packVisDagTri(pc.pass_bit, slot, t), eff_mat_idx, hlod);
        prims[t] = po;
    }
}

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_opaque(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices ClusterOpaqueVertOut verts[DAG_MAX_VERTICES],
    out indices uint3 tris[DAG_MAX_TRIANGLES],
    out primitives ClusterOpaquePrimOut prims[DAG_MAX_TRIANGLES]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint half_limit = DAG_TRI_LIMIT >> 1u;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], half_limit);
    bool valid = slot < total;
    // Two-sided opaque clusters live in the upper half `[DAG_TRI_LIMIT/2 .. up)`.
    if (pc.count_word_idx == CARGS_HW_TWOSIDED_PASS1 + 3u || pc.count_word_idx == CARGS_HW_TWOSIDED_PASS2 + 3u)
        slot += half_limit;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4 job = uint4(0u, 0u, 0xFFFF0000u, 0u);
    uint vcnt = 0u;
    uint tcnt = 0u;
    GpuDrawInstance inst;
    uint64_t page_bda = 0ull;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;

    if (valid) {
        job = unpackTriangleJob(((uint2*)pc.visible_clusters_bda)[slot]);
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
    float4x4 mvp = mul(cam.view_proj, model);
    VertexData* page_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
    uint64_t skin_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
    uint* page_tris = (uint*)(page_bda + uint64_t(hdr.triangles_off));
    uint m_voff = meshletVertexOffset(m);
    uint m_toff = meshletTriangleOffset(m);

    bool has_trample = hasClusterRvtFoliageTrample(cam, eff_mat_idx);
    RvtTrampleContext trample_ctx = initRvtTrampleContext(cam, model, has_trample);
    for (uint i = gtid.x; i < vcnt; i += 32u) {
        uint pvi = m_voff + i;
        VertexData v = page_verts[pvi];
        float3 local_pos = skinnedPosition(inst, pc.skin_mats_bda, skin_bda, pvi, v.pos);
        if (trample_ctx.active) {
            applyClusterRvtFoliageTrampleCtx(trample_ctx, cam.camera_world_pos.xyz, model, v.uv.y, local_pos);
        }
        ClusterOpaqueVertOut o;
        o.clip_pos = mul(mvp, float4(local_pos, 1.0));
        verts[i] = o;
    }

    bool reverse_winding = determinant((float3x3)model) < 0.0;
    for (uint t = gtid.x; t < tcnt; t += 32u) {
        uint packed = page_tris[m_toff + t];
        uint i0 = packed & 0xFFu;
        uint i1 = (packed >> 8u) & 0xFFu;
        uint i2 = (packed >> 16u) & 0xFFu;
        tris[t] = reverse_winding ? uint3(i0, i2, i1) : uint3(i0, i1, i2);
        ClusterOpaquePrimOut po;
        po.vis_id = packVisDagTri(pc.pass_bit, slot, t);
        prims[t] = po;
    }
}
