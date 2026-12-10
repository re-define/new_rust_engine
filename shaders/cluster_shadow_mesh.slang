// Stage 4: Hardware `VK_EXT_mesh_shader` Position-Only Coarse-LOD Shadow Caster (`cluster_shadow_mesh.slang`).
// Consumes slim 24-byte `VertexData` + 8-byte `GpuSkinVertex` + 96-byte `GpuDrawInstance`!
import common;

struct ClusterShadowPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t shadow_clusters_bda; // uint4[]: (inst_idx, meshlet_idx, 0, 0)
    uint64_t cluster_args_bda;    // uint[128]
    uint count_word_idx;          // 43 = near, 47 = far
    uint cascade_idx;             // 0 = near, 1 = far
};

[[vk::push_constant]] ConstantBuffer<ClusterShadowPush> pc;

struct ShadowVertOut {
    float4 position : SV_Position;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices ShadowVertOut verts[64],
    out indices uint3 tris[124]
) {
    uint slot = groupID.x + groupID.y * MESH_ROW_GROUPS;
    uint total = ((uint*)pc.cluster_args_bda)[pc.count_word_idx];
    bool valid = slot < total;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint4 job = uint4(0u, 0u, 0u, 0u);
    uint vcnt = 0u;
    uint tcnt = 0u;
    GpuDrawInstance inst;
    GpuMeshTableEntry mesh;
    GpuClusterAsset asset;
    GpuMeshlet m;

    if (valid) {
        job = ((uint4*)pc.shadow_clusters_bda)[slot];
        inst = ((GpuDrawInstance*)pc.instances_bda)[job.x];
        mesh = instMesh(inst, cam);
        asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
        m = ((GpuMeshlet*)asset.meshlets_bda)[job.y];
        vcnt = min(m.vertex_count, 64u);
        tcnt = min(m.triangle_count, 124u);
    }

    SetMeshOutputCounts(vcnt, tcnt);
    if (!valid || vcnt == 0u || tcnt == 0u) return;

    float4x4 model = instModelRel(inst, cam);
    float4x4 svp = (pc.cascade_idx == 0u) ? cam.shadow_view_proj : cam.shadow_view_proj_far;
    uint skin_cnt = instSkinCount(inst);
    VertexData* raw_verts = (VertexData*)asset.vertices_bda;
    uint* m_verts = (uint*)asset.meshlet_verts_bda;
    uint* m_tris = (uint*)asset.meshlet_tris_bda;

    for (uint i = gtid.x; i < vcnt; i += 32u) {
        uint gvi = m_verts[m.vertex_offset + i];
        VertexData v = raw_verts[gvi];
        float3 local_pos = v.pos;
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
                local_pos = mul(sm, float4(v.pos, 1.0)).xyz;
            }
        }
        float4 world4 = mul(model, float4(local_pos, 1.0));
        verts[i].position = mul(svp, world4);
    }

    for (uint t = gtid.x; t < tcnt; t += 32u) {
        uint packed = m_tris[m.triangle_offset + t];
        tris[t] = uint3(packed & 0xFFu, (packed >> 8u) & 0xFFu, (packed >> 16u) & 0xFFu);
    }
}
