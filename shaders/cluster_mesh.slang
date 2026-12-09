// Stage 3A: Hardware `VK_EXT_mesh_shader` Triangle Cluster Rasterizer (`cluster_mesh.slang`).
// - Consumes GPU-culled visible clusters from `cluster_occlusion.slang` via `vkCmdDrawMeshTasksIndirectEXT`
// - Each `[numthreads(32, 1, 1)]` workgroup cooperatively transforms up to 64 unique vertices and unpacks
//   up to 64 triangles from BDA `GpuMeshlet`, supporting BOTH static meshes AND 4-bone skeletal foliage
//   / UAF character skinning (ZERO WPO!), then feeds directly into `geometry_vis.slang::fs_main`!
import common;

struct ClusterMeshPush {
    uint64_t camera_bda;          // offset 0  (matches GeometryPush!)
    uint64_t instances_bda;       // offset 8
    uint64_t materials_bda;       // offset 16
    uint64_t skin_mats_bda;       // offset 24
    uint64_t visible_clusters_bda;// offset 32 (uint4[]: inst_idx, meshlet_idx, packed_fade, 0)
    uint64_t feedback_bda;        // offset 40
    uint count_word_idx;          // offset 48 (27 = pass1, 31 = pass2)
    uint outline_pass;            // offset 52 (0 = main geometry)
    uint64_t cluster_args_bda;    // offset 56 (uint[64])
};

[[vk::push_constant]] ConstantBuffer<ClusterMeshPush> pc;

struct ClusterVsOut {
    float4 clip_pos : SV_Position;
    [[vk::location(0)]] float3 world_pos : TEXCOORD0;
    [[vk::location(1)]] float3 world_normal : TEXCOORD1;
    [[vk::location(2)]] float2 uv : TEXCOORD2;
    [[vk::location(3)]] float4 cur_clip : TEXCOORD3;
    [[vk::location(4)]] float4 prev_clip : TEXCOORD4;
    [[vk::location(5)]] nointerpolation uint instance_idx : TEXCOORD5;
    [[vk::location(6)]] nointerpolation uint mat_idx : TEXCOORD6;
    [[vk::location(7)]] nointerpolation float4 tint : TEXCOORD7;
    [[vk::location(8)]] nointerpolation uint flags : TEXCOORD8;
    [[vk::location(9)]] float3 pal_albedo : TEXCOORD9;
    [[vk::location(10)]] float2 pal_rm : TEXCOORD10;
    [[vk::location(11)]] nointerpolation uint lod_fade : TEXCOORD11;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(32, 1, 1)]
void ms_main(
    uint3 groupID : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    out vertices ClusterVsOut verts[64],
    out indices uint3 tris[124]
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
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inst.material_idx];
    VertexData* raw_verts = (VertexData*)asset.vertices_bda;
    uint* m_verts = (uint*)asset.meshlet_verts_bda;
    uint* m_tris = (uint*)asset.meshlet_tris_bda;

    // 1. 32 threads cooperatively transform up to 64 unique vertices (2 verts/lane!)
    for (uint i = gtid.x; i < vcnt; i += 32u) {
        uint gvi = m_verts[m.vertex_offset + i];
        VertexData v = raw_verts[gvi];

        float3 pal_albedo = float3(1.0, 1.0, 1.0);
        float2 pal_rm = float2(mat.pbr_params.y, mat.pbr_params.x);
        if (mat.tex_slots.y != 0xFFFFFFFFu) {
            int p_slot = clamp((int)round(v.uv.x), 0, 7);
            float4 p_col = gTextures[NonUniformResourceIndex(mat.tex_slots.y)].Load(int3(p_slot, 0, 0));
            float4 p_rm  = gTextures[NonUniformResourceIndex(mat.tex_slots.y)].Load(int3(p_slot, 1, 0));
            pal_albedo = srgbToLinear(p_col.rgb);
            pal_rm = float2(clamp(p_rm.g, 0.06, 0.98), saturate(p_rm.b));
        }

        float3 local_pos = v.pos;
        float3 local_nrm = v.normal;
        float3 prev_local_pos = v.pos;

        // Unified GPU Skeletal Skinning (4-bone foliage wind OR UAF characters — zero WPO!)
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
                local_nrm = normalize(mul((float3x3)sm, v.normal));
                prev_local_pos = local_pos;
            }
        }

        float4 world4 = mul(inst.model, float4(local_pos, 1.0));
        float4 prev_world4 = mul(inst.prev_model, float4(prev_local_pos, 1.0));
        float3 world_n = normalize(mul((float3x3)inst.model, local_nrm));
        float4 clip = mul(cam.view_proj, world4);
        float4 prev_clip = mul(cam.prev_view_proj, prev_world4);

        ClusterVsOut o;
        o.clip_pos = clip;
        o.world_pos = world4.xyz;
        o.world_normal = world_n;
        o.uv = v.uv;
        o.cur_clip = clip;
        o.prev_clip = prev_clip;
        o.instance_idx = job.x;
        o.mat_idx = inst.material_idx;
        o.tint = inst.tint;
        o.flags = inst.flags;
        o.pal_albedo = pal_albedo;
        o.pal_rm = pal_rm;
        o.lod_fade = job.z;
        verts[i] = o;
    }

    // 2. 32 threads cooperatively unpack up to 64 compact triangles (`4 bytes/tri`!)
    for (uint t = gtid.x; t < tcnt; t += 32u) {
        uint packed = m_tris[m.triangle_offset + t];
        tris[t] = uint3(packed & 0xFFu, (packed >> 8u) & 0xFFu, (packed >> 16u) & 0xFFu);
    }
}
