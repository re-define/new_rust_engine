// Cluster triangle visibility and material alpha test.

import common;
import virtual_texture;

struct ClusterMeshPush {
    uint64_t camera_bda;          // offset 0
    uint64_t instances_bda;       // offset 8
    uint64_t materials_bda;       // offset 16
    uint64_t skin_mats_bda;       // offset 24
    uint64_t visible_clusters_bda;// offset 32
    uint64_t vis64_bda;           // offset 40 (`uint64_t[width * height]` canonical VisBuffer64!)
    uint64_t vt_table_bda;        // offset 48 (for optional alpha-cutout ONLY!)
    uint64_t cluster_args_bda;    // offset 56
    uint count_word_idx;          // offset 64 (27 = pass1, 31 = pass2)
    uint pass_bit;                // offset 68 (0 = pass1, 1 = pass2)
};

[[vk::push_constant]] ConstantBuffer<ClusterMeshPush> pc;

struct ClusterVisFragIn {
    float4 clip_pos : SV_Position;
    [[vk::location(0)]] float2 uv : TEXCOORD0;
    [[vk::location(1)]] nointerpolation uint3 vis_meta : TEXCOORD1; // visibility ID, material slot, HLOD mask
};

[shader("fragment")]
void fs_main(ClusterVisFragIn inp) {
    uint2 px = uint2(inp.clip_pos.xy);
    if (!hlodCovers(inp.vis_meta.z, px)) discard;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inp.vis_meta.y];
    if (mat.pbr_params.z > 0.0 && mat.tex_slots.x != 0xFFFFFFFFu) {
        if (vtSampleAlpha(cam, pc.vt_table_bda, mat.tex_slots.x, inp.uv) < mat.pbr_params.z) {
            discard;
        }
    }

    if (px.x < cam.screen_and_counts.x && px.y < cam.screen_and_counts.y) {
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        InterlockedMax(vis64[px.y * cam.screen_and_counts.x + px.x], packVis64(inp.clip_pos.z, inp.vis_meta.x));
    }
}
