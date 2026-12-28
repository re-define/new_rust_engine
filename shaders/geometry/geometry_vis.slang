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
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint trad_slot = pc.base_instance + inst_offset * pc.visible_stride;
    uint inst_idx = ((uint*)pc.visible_indices_bda)[trad_slot];
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    uint mat_idx = instMaterialIdx(inst);
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[mat_idx];
    VertexData v = ((VertexData*)mesh.vertex_bda)[vertex_id];

    float3 local_pos = v.pos;
    float3 local_nrm = unpackVertexNormal(v.oct_normal);

    uint4 j;
    float4 w;
    if (loadSkinWeights(inst, pc.skin_mats_bda, mesh.skin_verts_bda, vertex_id, j, w)) {
        float4x4 sm = blendedSkinMatrix(pc.skin_mats_bda, inst.skin_offset, j, w);
        local_pos = mul(sm, float4(v.pos, 1.0)).xyz;
        local_nrm = normalize(mul((float3x3)sm, local_nrm));
    }

    // Generic data-driven UV-flow surface displacement (enabled solely by `SHADING_WATER` + `custom_vec1.w > 0`)
    if (uint(round(mat.pbr_params.w)) == SHADING_WATER && mat.custom_vec1.w > 0.0) {
        float t = cam.camera_world_pos.w * mat.custom_vec1.x;
        float flow_spd = mat.custom_vec1.z;
        float wave = sin(v.uv.y * 28.0 - t * flow_spd + v.uv.x * 6.0) * mat.custom_vec1.w;
        local_pos += local_nrm * wave;
    }

    // Systematic RVT Height/Displacement vertex offset (`MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER`)
    // or GPU foliage trampling flatten (`MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE`, non-writer).
    float4x4 model_rel = instModelRel(inst, cam);
    uint mflags = mat.extra_slots.w;
    if ((mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
        == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
    {
        float3 abs_wp = mul(model_rel, float4(local_pos, 1.0)).xyz + cam.camera_world_pos.xyz;
        float dh = rvtSampleDisplacementDelta(cam, abs_wp.xz);
        float3 col0 = float3(model_rel[0][0], model_rel[1][0], model_rel[2][0]);
        float3 col1 = float3(model_rel[0][1], model_rel[1][1], model_rel[2][1]);
        float3 col2 = float3(model_rel[0][2], model_rel[1][2], model_rel[2][2]);
        float inst_scale = max(length(col0), max(length(col1), length(col2)));
        local_pos += local_nrm * (dh * rcp(max(inst_scale, 1e-4)));
    } else if ((mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE))
               == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE)
               && v.uv.y > 0.05)
    {
        float3 abs_wp = mul(model_rel, float4(local_pos, 1.0)).xyz + cam.camera_world_pos.xyz;
        float2 push_xz;
        float trample = rvtSampleFoliageTrample(cam, abs_wp.xz, push_xz);
        if (trample > 0.01) {
            float bend = trample * v.uv.y;
            local_pos.y *= (1.0 - 0.72 * bend);
            float3 push_local = mul(invert3x3((float3x3)model_rel), float3(push_xz.x, 0.0, push_xz.y));
            local_pos += push_local * (0.28 * bend);
        }
    }

    float4 world4 = mul(model_rel, float4(local_pos, 1.0));
    VsOut o;
    o.clip_pos = mul(cam.view_proj, world4);
    o.uv = v.uv;
    o.vis_meta = uint4(trad_slot, inst_idx, mat_idx, hlodMask(inst));
    return o;
}

[shader("fragment")]
void fs_main(VsOut inp, uint prim_id : SV_PrimitiveID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inp.vis_meta.z];
    if (mat.pbr_params.z > 0.0) {
        if (coverage(cam, pc.vt_table_bda, mat, inp.uv, ddx(inp.uv), ddy(inp.uv)) < mat.pbr_params.z) {
            discard;
        }
    }

    uint2 px = uint2(inp.clip_pos.xy);
    if (!hlodCovers(inp.vis_meta.w, px)) discard;
    if (px.x < cam.screen_and_counts.x && px.y < cam.screen_and_counts.y) {
        uint vis_id = packVisTradTri(pc.pass_bit, inp.vis_meta.x, inp.vis_meta.y, prim_id);
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        InterlockedMax(vis64[px.y * cam.screen_and_counts.x + px.x], packVis64(inp.clip_pos.z, vis_id));
    }
}

// Pure opaque indexed draw variant: zero `discard`, zero `GpuMaterial` fetch, full Hardware Early-Z!
[shader("fragment")]
[earlydepthstencil]
void fs_opaque(VsOut inp, uint prim_id : SV_PrimitiveID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint2 px = uint2(inp.clip_pos.xy);
    if (px.x < cam.screen_and_counts.x && px.y < cam.screen_and_counts.y) {
        uint vis_id = packVisTradTri(pc.pass_bit, inp.vis_meta.x, inp.vis_meta.y, prim_id);
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        InterlockedMax(vis64[px.y * cam.screen_and_counts.x + px.x], packVis64(inp.clip_pos.z, vis_id));
    }
}
