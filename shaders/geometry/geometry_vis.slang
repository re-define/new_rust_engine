// Indexed meshes use one visible-list slot per 16-bit primitive segment.
// The low segment also supplies the instance to the vertex shader.
import core.common;
import core.skinning;
import core.virtual_texture;

struct GeometryPush {
    uint64_t camera_bda;          // offset 0
    uint64_t instances_bda;       // offset 8
    uint64_t materials_bda;       // offset 16
    uint64_t skin_mats_bda;       // offset 24
    uint64_t visible_indices_bda; // offset 32
    uint64_t vis64_bda;           // offset 40
    uint64_t vt_table_bda;        // offset 48
    uint base_instance;           // offset 56
    uint pass_bit;                // offset 60
    uint visible_stride;
    uint pad;
};

[[vk::push_constant]] ConstantBuffer<GeometryPush> pc;

struct VsOut {
    float4 clip_pos : SV_Position;
    [[vk::location(0)]] float2 uv : TEXCOORD0;
    [[vk::location(1)]] nointerpolation uint4 vis_meta : TEXCOORD1;
};

[shader("vertex")]
VsOut vs_main(uint vertex_id : SV_VertexID, uint inst_offset : SV_InstanceID) {
    GpuCamera* cam = (GpuCamera*)pc.camera_bda;
    uint trad_slot = pc.base_instance + inst_offset * pc.visible_stride;
    uint inst_idx = ((uint*)pc.visible_indices_bda)[trad_slot];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh = ((GpuMeshTableEntry*)cam->mesh_table_bda)[instMeshIdx(inst)];
    uint mat_idx = instMaterialIdx(inst);
    GpuMaterial* mat = &((GpuMaterial*)pc.materials_bda)[mat_idx];
    VertexData v = ((VertexData*)mesh.vertex_bda)[vertex_id];

    float3 local_pos = v.pos;
    float3 local_nrm = unpackVertexNormal(v.oct_normal);
    skinPositionNormal(inst, pc.skin_mats_bda, mesh.skin_verts_bda, vertex_id, local_pos, local_nrm);

    // Generic data-driven UV-flow surface displacement (enabled solely by `SHADING_WATER` + `custom_vec1.w > 0`)
    if (uint(round(mat->pbr_params.w)) == SHADING_WATER && mat->custom_vec1.w > 0.0) {
        float4 cv1 = mat->custom_vec1;
        float t = cam->camera_world_pos.w * cv1.x;
        float wave = sin(v.uv.y * 28.0 - t * cv1.z + v.uv.x * 6.0) * cv1.w;
        local_pos += local_nrm * wave;
    }

    // Systematic RVT Height/Displacement vertex offset (`MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER`)
    // or GPU foliage trampling flatten (`MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE`, non-writer).
    float3 origin_delta = cam->scene_origin_delta.xyz;
    float4x4 model_rel = float4x4(
        float4(inst.model_row0.xyz, inst.model_row0.w - origin_delta.x),
        float4(inst.model_row1.xyz, inst.model_row1.w - origin_delta.y),
        float4(inst.model_row2.xyz, inst.model_row2.w - origin_delta.z),
        float4(0.0, 0.0, 0.0, 1.0)
    );
    uint mflags = mat->extra_slots.w;
    if ((mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
        == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
    {
        float3 abs_wp = mul(model_rel, float4(local_pos, 1.0)).xyz + cam->camera_world_pos.xyz;
        float dh = rvtSampleDisplacementDelta(*cam, abs_wp.xz);
        float inst_scale = maxAxisScale(model_rel);
        local_pos += local_nrm * (dh * rcp(max(inst_scale, 1e-4)));
    } else if ((mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE))
               == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE))
    {
        applyClusterRvtFoliageTrampleUnchecked(*cam, model_rel, v.uv.y, local_pos);
    }

    float4 world4 = mul(model_rel, float4(local_pos, 1.0));
    VsOut o;
    o.clip_pos = mul(cam->view_proj, world4);
    o.uv = v.uv;
    o.vis_meta = uint4(trad_slot, inst_idx, mat_idx, hlodMask(inst));
    return o;
}

[shader("fragment")]
void fs_main(VsOut inp, uint prim_id : SV_PrimitiveID) {
    // Evaluate quad screen-space derivatives before any conditional `discard` (SPIR-V uniform quad rule).
    float2 duv_dx = ddx(inp.uv);
    float2 duv_dy = ddy(inp.uv);
    uint2 px = uint2(inp.clip_pos.xy);
    if (!hlodCovers(inp.vis_meta.w, px)) discard;

    GpuCamera* cam = (GpuCamera*)pc.camera_bda;
    uint2 scr = cam->screen_and_counts.xy;
    if (px.x >= scr.x || px.y >= scr.y) discard;

    uint vis_id = packVisTradTri(pc.pass_bit, inp.vis_meta.x, inp.vis_meta.y, prim_id);
    uint flat_px = px.y * scr.x + px.x;
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    uint64_t key = packVis64(inp.clip_pos.z, vis_id);
    if (vis64[flat_px] >= key) discard;

    GpuMaterial* mat = &((GpuMaterial*)pc.materials_bda)[inp.vis_meta.z];
    float cutoff = mat->pbr_params.z;
    if (cutoff > 0.0) {
        if (coveragePtr(cam->svt_page_table_bda, pc.vt_table_bda, mat, inp.uv, duv_dx, duv_dy) < cutoff) {
            discard;
        }
    }
    InterlockedMax(vis64[flat_px], key);
}

// Pure opaque indexed draw variant: zero `discard`, zero `GpuMaterial` fetch, full Hardware Early-Z!
[shader("fragment")]
[earlydepthstencil]
void fs_opaque(VsOut inp, uint prim_id : SV_PrimitiveID) {
    GpuCamera* cam = (GpuCamera*)pc.camera_bda;
    uint2 scr = cam->screen_and_counts.xy;
    uint2 px = uint2(inp.clip_pos.xy);
    if (px.x < scr.x && px.y < scr.y) {
        uint vis_id = packVisTradTri(pc.pass_bit, inp.vis_meta.x, inp.vis_meta.y, prim_id);
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        InterlockedMax(vis64[px.y * scr.x + px.x], packVis64(inp.clip_pos.z, vis_id));
    }
}
