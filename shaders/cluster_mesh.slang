// Stage 3A: Decoupled Hardware `VK_EXT_mesh_shader` Visibility-Buffer Triangle Rasterizer (`cluster_mesh.slang`).
// - ZERO material evaluation! ZERO normals/motion/GBuffer payload -> tiny 24B/vert + 16B/prim output
//   for maximum SM occupancy on RTX 5070!
// - Cooperatively transforms up to 64 unique vertices and unpacks up to 124 triangles per meshlet
//   (supporting 4-bone skeletal foliage & UAF character skinning), feeding `vis_tri_frag.slang`!
import common;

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
    [[vk::location(1)]] nointerpolation uint4 vis_meta : TEXCOORD1; // x: vis_id, y: inst_idx, z: mat_idx, w: lod_fade
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices ClusterVertOut verts[64],
    out indices uint3 tris[124],
    out primitives ClusterPrimOut prims[124]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = ((uint*)pc.cluster_args_bda)[pc.count_word_idx];
    bool valid = slot < total;

    uint4 job = uint4(0u, 0u, 0xFFFF0000u, 0u);
    uint vcnt = 0u;
    uint tcnt = 0u;
    GpuDrawInstance inst;
    GpuClusterAsset asset;
    GpuMeshlet m;

    if (valid) {
        job = ((uint4*)pc.visible_clusters_bda)[slot];
        inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
        asset = *(GpuClusterAsset*)inst.cluster_asset_bda;
        m = ((GpuMeshlet*)asset.meshlets_bda)[job.y];
        vcnt = min(m.vertex_count, 64u);
        tcnt = min(m.triangle_count, 124u);
    }

    SetMeshOutputCounts(vcnt, tcnt);
    if (!valid || vcnt == 0u || tcnt == 0u) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    VertexData* raw_verts = (VertexData*)asset.vertices_bda;
    uint* m_verts = (uint*)asset.meshlet_verts_bda;
    uint* m_tris = (uint*)asset.meshlet_tris_bda;

    // 1. Transform up to 64 unique vertices (position + UV ONLY — 5.5× smaller output payload!)
    for (uint i = gtid.x; i < vcnt; i += 32u) {
        uint gvi = m_verts[m.vertex_offset + i];
        VertexData v = raw_verts[gvi];
        float3 local_pos = v.pos;

        if (inst.skin_offset != 0xFFFFFFFFu && pc.skin_mats_bda != 0) {
            float4x4* skins = (float4x4*)pc.skin_mats_bda;
            float wsum = v.weights.x + v.weights.y + v.weights.z + v.weights.w;
            if (wsum > 1e-4) {
                float4 w = v.weights / wsum;
                uint4 j = min(v.joints, uint4(inst.skin_count - 1u));
                float4x4 sm = skins[inst.skin_offset + j.x] * w.x
                            + skins[inst.skin_offset + j.y] * w.y
                            + skins[inst.skin_offset + j.z] * w.z
                            + skins[inst.skin_offset + j.w] * w.w;
                local_pos = mul(sm, float4(v.pos, 1.0)).xyz;
            }
        }

        float4 world4 = mul(inst.model, float4(local_pos, 1.0));
        ClusterVertOut o;
        o.clip_pos = mul(cam.view_proj, world4);
        o.uv = v.uv;
        verts[i] = o;
    }

    // 2. Unpack up to 124 triangles + emit per-primitive Visibility Buffer ID!
    for (uint t = gtid.x; t < tcnt; t += 32u) {
        uint packed = m_tris[m.triangle_offset + t];
        tris[t] = uint3(packed & 0xFFu, (packed >> 8u) & 0xFFu, (packed >> 16u) & 0xFFu);
        ClusterPrimOut po;
        po.vis_meta = uint4(packVisDagTri(pc.pass_bit, slot, t), job.x, inst.material_idx, job.z);
        prims[t] = po;
    }
}
