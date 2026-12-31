// Cluster triangle visibility and material alpha test.

import core.common;
#include "geometry/raster_work.slang"
import core.virtual_texture;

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

struct ClusterOpaqueFragIn {
    float4 clip_pos : SV_Position;
    [[vk::location(0)]] nointerpolation uint vis_id : TEXCOORD0;
};

void drawClusterMasked<let AUDIT : bool>(ClusterVisFragIn inp) {
    // Evaluate quad screen-space derivatives before any conditional `discard` (SPIR-V uniform quad rule).
    float2 duv_dx = ddx(inp.uv);
    float2 duv_dy = ddy(inp.uv);
    uint2 px = uint2(inp.clip_pos.xy);
    if (!hlodCovers(inp.vis_meta.z, px)) discard;

    GpuCamera* cam = (GpuCamera*)pc.camera_bda;
    uint2 scr = cam->screen_and_counts.xy;
    bool in_bounds = px.x < scr.x && px.y < scr.y;
    uint flat_px = px.y * scr.x + px.x;
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    uint64_t key = packVis64(inp.clip_pos.z, inp.vis_meta.x);
    // Relaxed VisBuffer64 Early-Z pre-test before GpuMaterial/SVT fetch: skips alpha-test on
    // occluded fragments (including Pass-2 hits behind Pass-1 SW micro-triangles or tessellation).
    if (!AUDIT) {
        if (!in_bounds) discard;
        if (loadContestedVisibility(vis64, flat_px) >= key) discard;
    }

    GpuMaterial* mat = &((GpuMaterial*)pc.materials_bda)[inp.vis_meta.y];
    uint64_t fb = 0;
    if (AUDIT) fb = ((GpuVisFrameDesc*)cam->vis_frame_bda)->feedback_bda;
    float cutoff = mat->pbr_params.z;
    if (cutoff > 0.0) {
        bool reject = coveragePtr(cam->svt_page_table_bda, pc.vt_table_bda, mat, inp.uv, duv_dx, duv_dy) < cutoff;
        if (AUDIT) {
            auditSum(fb, FB_AUDIT_HW_MASK, 1);
            auditSum(fb, FB_AUDIT_HW_MASK_REJECT, uint(reject));
        }
        if (reject) discard;
    }
    if (in_bounds) {
        bool lost = submitVisibility<AUDIT>(vis64, flat_px, key);
        if (AUDIT) {
            auditSum(fb, FB_AUDIT_HW_COVERED, 1);
            auditSum(fb, FB_AUDIT_HW_LOST, uint(lost));
        }
    }
}

void drawClusterOpaque<let AUDIT : bool>(ClusterOpaqueFragIn inp) {
    uint2 px = uint2(inp.clip_pos.xy);
    // Read only `screen_and_counts.xy` via pointer instead of copying the 864 B `GpuCamera` struct!
    GpuCamera* cam = (GpuCamera*)pc.camera_bda;
    uint2 scr = cam->screen_and_counts.xy;
    if (px.x < scr.x && px.y < scr.y) {
        bool lost = submitVisibility<AUDIT>((uint64_t*)pc.vis64_bda, px.y * scr.x + px.x,
                                            packVis64(inp.clip_pos.z, inp.vis_id));
        if (AUDIT) {
            uint64_t fb = ((GpuVisFrameDesc*)cam->vis_frame_bda)->feedback_bda;
            auditSum(fb, FB_AUDIT_HW_COVERED, 1);
            auditSum(fb, FB_AUDIT_HW_LOST, uint(lost));
        }
    }
}

[shader("fragment")]
void fs_main(ClusterVisFragIn inp) { drawClusterMasked<false>(inp); }
[shader("fragment")]
void fs_audit(ClusterVisFragIn inp) { drawClusterMasked<true>(inp); }

// Depth may be written before shading only when no lane can discard.
// Zero `GpuMaterial` fetch, zero UV interpolation!
[shader("fragment")]
[earlydepthstencil]
void fs_opaque(ClusterOpaqueFragIn inp) { drawClusterOpaque<false>(inp); }
[shader("fragment")]
[earlydepthstencil]
void fs_opaque_audit(ClusterOpaqueFragIn inp) { drawClusterOpaque<true>(inp); }
