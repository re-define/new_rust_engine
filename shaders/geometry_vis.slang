// Modular Geometry + Visibility Buffer + GBuffer + Motion Vectors Pass
// Supports Static, Cluster LOD, Wind-animated Voxel Foliage, GPU Skinned Characters, and Cascade Water.
import common;

struct GeometryPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t materials_bda;
    uint64_t skin_mats_bda;
    uint base_instance;
    uint outline_pass; // 0 = main geometry, 1 = backface hull outline
    uint _p0;
    uint _p1;
};

[[vk::push_constant]] ConstantBuffer<GeometryPush> pc;

struct VsOut {
    float4 clip_pos : SV_Position;
    float3 world_pos : TEXCOORD0;
    float3 world_normal : TEXCOORD1;
    float2 uv : TEXCOORD2;
    float4 cur_clip : TEXCOORD3;
    float4 prev_clip : TEXCOORD4;
    nointerpolation uint instance_idx : TEXCOORD5;
    nointerpolation uint mat_idx : TEXCOORD6;
    nointerpolation float4 tint : TEXCOORD7;
    nointerpolation uint flags : TEXCOORD8;
    float3 pal_albedo : TEXCOORD9;
    float2 pal_rm : TEXCOORD10;
};

[shader("vertex")]
VsOut vs_main(uint vertex_id : SV_VertexID, uint inst_offset : SV_InstanceID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint inst_idx = pc.base_instance + inst_offset;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inst.material_idx];
    VertexData v = ((VertexData*)inst.vertex_bda)[vertex_id];

    // Barycentric-prefiltered SurfacePalette decode at vertex stage:
    // - Exact 1-tap palette value when all 3 triangle vertices share the same slot (sharp close-ups).
    // - Smooth linear albedo + (roughness, metallic) blend across mixed-slot triangles (e.g. Corinthian
    //   Arches, Pylon crests, Floating Islands), eliminating ghost intermediate material stripes and
    //   Voronoi round(uv.x) popping/flickering under TAA sub-pixel jitter!
    float3 pal_albedo = float3(1.0, 1.0, 1.0);
    float2 pal_rm = float2(mat.pbr_params.y, mat.pbr_params.x);
    if (mat.tex_slots.y != 0xFFFFFFFFu) {
        int slot = clamp((int)round(v.uv.x), 0, 7);
        float4 p_col = gTextures[NonUniformResourceIndex(mat.tex_slots.y)].Load(int3(slot, 0, 0));
        float4 p_rm  = gTextures[NonUniformResourceIndex(mat.tex_slots.y)].Load(int3(slot, 1, 0));
        pal_albedo = srgbToLinear(p_col.rgb);
        pal_rm = float2(clamp(p_rm.g, 0.06, 0.98), saturate(p_rm.b));
    }

    float3 local_pos = v.pos;
    float3 local_nrm = v.normal;
    float3 prev_local_pos = v.pos;

    // 1. GPU Skinning (when entity carries HAS_SKELETON and valid skin_offset)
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

    // 2. Procedural GPU Wind sway for foliage / botanical groves
    if ((inst.flags & 1u) != 0u) {
        float t = cam.camera_world_pos.w;
        float wind = cam.moon_dir_and_wind.w;
        float height_w = saturate(local_pos.y * 0.18);
        float phase = t * 1.85 + inst.model[0][3] * 0.17 + inst.model[2][3] * 0.13 + local_pos.y * 0.5;
        float sway_x = sin(phase) * 0.14 * wind * height_w;
        float sway_z = cos(phase * 0.83) * 0.10 * wind * height_w;
        local_pos.x += sway_x;
        local_pos.z += sway_z;

        float phase_prev = (t - 0.0166) * 1.85 + inst.model[0][3] * 0.17 + inst.model[2][3] * 0.13 + local_pos.y * 0.5;
        prev_local_pos.x += sin(phase_prev) * 0.14 * wind * height_w;
        prev_local_pos.z += cos(phase_prev * 0.83) * 0.10 * wind * height_w;
    }

    // 3. Animated cascade waterfall wave ripples
    if ((inst.flags & 2u) != 0u) {
        float t = cam.camera_world_pos.w;
        float wave = sin(v.uv.y * 28.0 - t * 9.0 + v.uv.x * 6.0) * 0.045;
        local_pos += local_nrm * wave;
    }

    // 4. Optional Hull Backface Cartoon Outline extrusion
    if (pc.outline_pass != 0u) {
        local_pos += normalize(local_nrm) * 0.018;
    }

    float4 world4 = mul(inst.model, float4(local_pos, 1.0));
    float4 prev_world4 = mul(inst.prev_model, float4(prev_local_pos, 1.0));
    float3 world_n = normalize(mul((float3x3)inst.model, local_nrm));

    float4 clip = mul(cam.view_proj, world4);
    float4 prev_clip = mul(cam.prev_view_proj, prev_world4);

    VsOut o;
    o.clip_pos = clip;
    o.world_pos = world4.xyz;
    o.world_normal = world_n;
    o.uv = v.uv;
    o.cur_clip = clip;
    o.prev_clip = prev_clip;
    o.instance_idx = inst_idx;
    o.mat_idx = inst.material_idx;
    o.tint = inst.tint;
    o.flags = inst.flags;
    o.pal_albedo = pal_albedo;
    o.pal_rm = pal_rm;
    return o;
}

struct FsOut {
    uint2 visibility : SV_Target0;     // RG32UI: (instance_id + 1, primitive_id)
    float4 gbuf_albedo : SV_Target1;   // RGB: linear albedo, A: shading_model / 8.0
    float4 gbuf_normal : SV_Target2;   // RGB: world normal, A: roughness
    float4 gbuf_pos_met : SV_Target3;  // RGB: camera-relative pos, A: metallic
    float2 motion : SV_Target4;        // RG16F: NDC velocity
};

[shader("fragment")]
FsOut fs_main(VsOut inp, uint prim_id : SV_PrimitiveID) {
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inp.mat_idx];
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float3 albedo = mat.base_color.rgb * inp.tint.rgb;
    float metallic = mat.pbr_params.x;
    float roughness = mat.pbr_params.y;
    uint shading = (uint)(mat.pbr_params.w + 0.5);

    // Barycentric-prefiltered 2-row Citadel SurfacePalette (decoded per-vertex to eliminate ghost slots & flicker)
    if (mat.tex_slots.y != 0xFFFFFFFFu) {
        albedo *= inp.pal_albedo;
        roughness = clamp(inp.pal_rm.x, 0.06, 0.98);
        metallic = saturate(inp.pal_rm.y);
    } else if (mat.tex_slots.x != 0xFFFFFFFFu) {
        float4 tex = gTextures[NonUniformResourceIndex(mat.tex_slots.x)].Sample(gSamplers[0], inp.uv);
        if (mat.pbr_params.z > 0.0 && tex.a < mat.pbr_params.z) {
            discard;
        }
        albedo *= srgbToLinear(tex.rgb);
    }

    // Cascade waterfall animated foam & turquoise refraction tint
    if (shading == SHADING_WATER) {
        float t = cam.camera_world_pos.w;
        float streak = sin(inp.uv.y * 42.0 - t * 11.0 + sin(inp.uv.x * 16.0) * 1.5);
        float foam = smoothstep(0.55, 0.95, streak) * 0.75;
        albedo = lerp(float3(0.03, 0.28, 0.34), float3(0.88, 0.95, 0.98), foam);
        roughness = lerp(0.08, 0.55, foam);
        metallic = 0.05;
    }

    // Subtle procedural stone/soil micro-variation so plaza & hills stay crisp
    if (shading == SHADING_TERRAIN) {
        float grid = sin(inp.world_pos.x * 1.8) * sin(inp.world_pos.z * 1.8);
        albedo *= (0.94 + 0.06 * grid);
    }

    // Emissive crystal orbs pack boost into albedo with SHADING_EMITTER
    if (shading == SHADING_EMITTER) {
        albedo = max(albedo, mat.emissive_and_flags.rgb) * 3.2;
    }

    // Hull outline sentinel
    uint2 vis = uint2(inp.instance_idx + 1u, prim_id);
    if (pc.outline_pass != 0u) {
        vis = uint2(0u, 1u);
        albedo = float3(0.02, 0.02, 0.03);
        shading = SHADING_EMITTER;
    }

    // Remove projection sub-pixel jitter from current clip to match unjittered prev_clip cleanly
    float2 cur_ndc = inp.cur_clip.xy / max(abs(inp.cur_clip.w), 1e-5) + cam.jitter_and_flags.xy;
    float2 prev_ndc = inp.prev_clip.xy / max(abs(inp.prev_clip.w), 1e-5);
    float2 vel = (cur_ndc - prev_ndc) * 0.5;

    // Tokuyoshi & Kaplanyan Geometric Specular AA: widen roughness on sub-pixel high-curvature normals
    // to eliminate metallic gold/bronze firefly sparkle while keeping flat mirrors razor-sharp!
    float3 wn = normalize(inp.world_normal);
    float3 dndu = ddx(wn);
    float3 dndv = ddy(wn);
    float normVar = 0.25 * (dot(dndu, dndu) + dot(dndv, dndv));
    float specAaR2 = min(2.0 * normVar, 0.18);
    float filteredRough = sqrt(saturate(roughness * roughness + specAaR2));

    FsOut o;
    o.visibility = vis;
    o.gbuf_albedo = float4(albedo, (float(shading) + 0.1) / 8.0);
    o.gbuf_normal = float4(wn, clamp(filteredRough, 0.08, 0.99));
    o.gbuf_pos_met = float4(inp.world_pos, saturate(metallic));
    o.motion = vel;
    return o;
}
