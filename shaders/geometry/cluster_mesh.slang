// Main-view triangle visibility. Both mesh entries share page, transform and
// winding rules, with distinct payloads for masked and opaque fragments.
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

struct MeshletDraw {
    uint slot, part, vcnt, tcnt;
    GpuDrawInstance inst;
    uint64_t page;
    GpuGeomPageHeader header;
    GpuMeshlet meshlet;
};

MeshletDraw loadDraw<let COVERAGE:bool>(GpuCamera cam, uint3 groupID) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint half_limit = DAG_TRI_LIMIT >> 1u;
    uint total = min(((uint*)pc.cluster_args_bda)[pc.count_word_idx], half_limit);
    bool valid = slot < total;
    // Two-sided jobs grow up from the midpoint. Masked and HLOD jobs grow down
    // from the tail. Visibility IDs always refer to the resulting physical slot.
    if (COVERAGE) {
        if (pc.count_word_idx == CARGS_HW_COVERAGE_PASS1 + 3u ||
            pc.count_word_idx == CARGS_HW_COVERAGE_PASS2 + 3u)
            slot = DAG_TRI_LIMIT - 1u - slot;
    } else if (pc.count_word_idx == CARGS_HW_TWOSIDED_PASS1 + 3u ||
               pc.count_word_idx == CARGS_HW_TWOSIDED_PASS2 + 3u) {
        slot += half_limit;
    }

    MeshletDraw draw = (MeshletDraw)0;
    if (valid) {
        uint4 job = unpackTriangleJob(((uint2*)pc.visible_clusters_bda)[slot]);
        draw.slot = slot;
        draw.part = job.w;
        draw.inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
        fetchPagedCluster(cam, job.y, draw.page, draw.header, draw.meshlet);
        draw.vcnt = min(meshletVertexCount(draw.meshlet), DAG_MAX_VERTICES);
        draw.tcnt = min(meshletTriangleCount(draw.meshlet), DAG_MAX_TRIANGLES);
    }
    SetMeshOutputCounts(draw.vcnt, draw.tcnt);
    return draw;
}

struct ClusterDraw {
    uint material;
    uint vertex_base, triangle_base;
    VertexData* vertices;
    uint* triangles;
    uint64_t skin_bda;
    GpuDrawInstance inst;
    float4x4 model, mvp;
    float3 camera_pos;
    RvtTrampleContext trample;
};

ClusterDraw prepareDraw(GpuCamera cam, MeshletDraw cluster) {
    ClusterDraw draw;
    draw.inst = cluster.inst;
    GpuMeshTableEntry mesh;
    float4x4 lod;
    resolveAssemblyEffective(cam, draw.inst, pc.skin_mats_bda, cluster.part, mesh, draw.material, draw.model, lod);
    draw.mvp = mul(cam.view_proj, draw.model);
    draw.camera_pos = cam.camera_world_pos.xyz;
    draw.vertices = (VertexData*)(cluster.page + uint64_t(cluster.header.vertices_off));
    draw.skin_bda = cluster.header.skin_verts_off != 0u ? cluster.page + uint64_t(cluster.header.skin_verts_off) : 0ull;
    draw.triangles = (uint*)(cluster.page + uint64_t(cluster.header.triangles_off));
    draw.vertex_base = meshletVertexOffset(cluster.meshlet);
    draw.triangle_base = meshletTriangleOffset(cluster.meshlet);
    draw.trample = initRvtTrampleContext(cam, draw.model, hasClusterRvtFoliageTrample(cam, draw.material));
    return draw;
}

ClusterVertOut clusterVertex(ClusterDraw draw, uint i) {
    uint pvi = draw.vertex_base + i;
    VertexData v = draw.vertices[pvi];
    float3 p = skinnedPosition(draw.inst, pc.skin_mats_bda, draw.skin_bda, pvi, v.pos);
    if (draw.trample.active)
        applyClusterRvtFoliageTrampleCtx(draw.trample, draw.camera_pos, draw.model, v.uv.y, p);
    ClusterVertOut o;
    o.clip_pos = mul(draw.mvp, float4(p, 1.0));
    o.uv = v.uv;
    return o;
}

uint3 clusterIndices(ClusterDraw draw, uint t, bool reverse_winding) {
    uint packed = draw.triangles[draw.triangle_base + t];
    uint3 tri = (uint3(packed) >> uint3(0u, 8u, 16u)) & 0xffu;
    return reverse_winding ? tri.xzy : tri;
}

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
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    MeshletDraw cluster = loadDraw<true>(cam, groupID);
    if (min(cluster.vcnt, cluster.tcnt) == 0u) return;
    ClusterDraw draw = prepareDraw(cam, cluster);
    for (uint i = gtid.x; i < cluster.vcnt; i += 32u)
        verts[i] = clusterVertex(draw, i);

    bool reverse_winding = determinant((float3x3)draw.model) < 0.0;
    uint hlod = hlodMask(draw.inst);
    for (uint t = gtid.x; t < cluster.tcnt; t += 32u) {
        tris[t] = clusterIndices(draw, t, reverse_winding);
        ClusterPrimOut po;
        po.vis_meta = uint3(packVisDagTri(pc.pass_bit, cluster.slot, t), draw.material, hlod);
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
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    MeshletDraw cluster = loadDraw<false>(cam, groupID);
    if (min(cluster.vcnt, cluster.tcnt) == 0u) return;
    ClusterDraw draw = prepareDraw(cam, cluster);
    for (uint i = gtid.x; i < cluster.vcnt; i += 32u) {
        ClusterOpaqueVertOut o;
        o.clip_pos = clusterVertex(draw, i).clip_pos;
        verts[i] = o;
    }

    bool reverse_winding = determinant((float3x3)draw.model) < 0.0;
    for (uint t = gtid.x; t < cluster.tcnt; t += 32u) {
        tris[t] = clusterIndices(draw, t, reverse_winding);
        ClusterOpaquePrimOut po;
        po.vis_id = packVisDagTri(pc.pass_bit, cluster.slot, t);
        prims[t] = po;
    }
}
