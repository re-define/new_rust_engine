// Decoupled Geometry-Only Visibility Buffer Pass for Traditional Meshes (`geometry_vis.slang`:
// Streaming Terrain, Glacial Water, Pre-baked Horizon Proxies, and Cartoon Outline Hulls).
// Consumes slim 24-byte `VertexData` + optional 8-byte `GpuSkinVertex` + 96-byte `GpuDrawInstance`
// + 16-bit `prim_id` (65,536 triangles per traditional mesh without overflow!).
import common;
import virtual_texture;

struct GeometryPush {
    uint64_t camera_bda;          // offset 0
    uint64_t instances_bda;       // offset 8
    uint64_t materials_bda;       // offset 16
    uint64_t skin_mats_bda;       // offset 24
    uint64_t visible_indices_bda; // offset 32
    uint64_t vis64_bda;           // offset 40
    uint64_t vt_table_bda;        // offset 48
    uint base_instance;           // offset 56
    uint outline_pass;            // offset 60
    uint pass_bit;                // offset 64
    uint _pad0;                   // offset 68
};

[[vk::push_constant]] ConstantBuffer<GeometryPush> pc;

struct VsOut {
    float4 clip_pos : SV_Position;
    [[vk::location(0)]] float2 uv : TEXCOORD0;
    [[vk::location(1)]] nointerpolation uint3 vis_meta : TEXCOORD1;
};

[shader("vertex")]
VsOut vs_main(uint vertex_id : SV_VertexID, uint inst_offset : SV_InstanceID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint trad_slot = pc.base_instance + inst_offset;
    uint inst_idx = (pc.visible_indices_bda != 0)
        ? ((uint*)pc.visible_indices_bda)[trad_slot]
        : trad_slot;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inst.material_idx];
    VertexData v = ((VertexData*)mesh.vertex_bda)[vertex_id];

    float3 local_pos = v.pos;
    float3 local_nrm = unpackVertexNormal(v.oct_normal);
    uint skin_cnt = instSkinCount(inst);

    if (inst.skin_offset != 0xFFFFFFFFu && pc.skin_mats_bda != 0 && skin_cnt > 0u && mesh.skin_verts_bda != 0) {
        uint4 j;
        float4 w;
        unpackSkinVertex(mesh.skin_verts_bda, vertex_id, j, w);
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
            local_nrm = normalize(mul((float3x3)sm, local_nrm));
        }
    }

    if ((instFlags(inst) & 2u) != 0u && (mat.extra_slots.w & 2u) == 0u) {
        float t = cam.camera_world_pos.w;
        float wave = sin(v.uv.y * 28.0 - t * 9.0 + v.uv.x * 6.0) * 0.045;
        local_pos += local_nrm * wave;
    }

    if (pc.outline_pass != 0u) {
        local_pos += normalize(local_nrm) * 0.018;
    }

    float4 world4 = mul(instModelRel(inst, cam), float4(local_pos, 1.0));
    VsOut o;
    o.clip_pos = mul(cam.view_proj, world4);
    o.uv = v.uv;
    o.vis_meta = uint3(trad_slot, inst_idx, inst.material_idx);
    return o;
}

[shader("fragment")]
void fs_main(VsOut inp, uint prim_id : SV_PrimitiveID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inp.vis_meta.z];
    if (pc.outline_pass == 0u && mat.pbr_params.z > 0.0 && mat.tex_slots.x != 0xFFFFFFFFu) {
        if (vtSampleAlpha(cam, pc.vt_table_bda, mat.tex_slots.x, inp.uv) < mat.pbr_params.z) {
            discard;
        }
    }

    uint2 px = uint2(inp.clip_pos.xy);
    if (px.x < cam.screen_and_counts.x && px.y < cam.screen_and_counts.y) {
        uint vis_id = (pc.outline_pass != 0u)
            ? packVisOutline(inp.vis_meta.y)
            : packVisTradTri(pc.pass_bit, inp.vis_meta.x, prim_id);
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        InterlockedMax(vis64[px.y * cam.screen_and_counts.x + px.x], packVis64(inp.clip_pos.z, vis_id));
    }
}
