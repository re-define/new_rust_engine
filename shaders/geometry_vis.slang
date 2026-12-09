// Modular Geometry + Visibility Buffer + GBuffer + Motion Vectors Pass
// Supports Static, Cluster LOD, Skeletal-Animated & Distant Voxel Foliage (zero WPO!),
// Normal/ARM PBR textures, World-Space Tri-Planar Alpine Terrain, GPU Skinned Characters, and Glacial Water.
import common;

struct GeometryPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t materials_bda;
    uint64_t skin_mats_bda;
    uint64_t visible_indices_bda;
    uint64_t feedback_bda;   // uint[32] GPU SVT virtual texture tile feedback + telemetry
    uint base_instance;
    uint outline_pass; // 0 = main geometry, 1 = backface hull outline
};

[[vk::push_constant]] ConstantBuffer<GeometryPush> pc;

struct VsOut {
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

// Fast procedural 2D hash / value noise for alpine snow drift & ironstone geological strata
float hash21(float2 p) {
    p = frac(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return frac(p.x * p.y);
}

float vnoise2(float2 p) {
    float2 i = floor(p);
    float2 f = frac(p);
    f = f * f * (3.0 - 2.0 * f);
    float a = hash21(i);
    float b = hash21(i + float2(1.0, 0.0));
    float c = hash21(i + float2(0.0, 1.0));
    float d = hash21(i + float2(1.0, 1.0));
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}

float fbm2(float2 p) {
    float v = 0.0;
    float a = 0.5;
    for (int k = 0; k < 4; ++k) {
        v += a * vnoise2(p);
        p = p * 2.03 + float2(17.1, 31.7);
        a *= 0.5;
    }
    return v;
}

// Screen-space cotangent frame (Schuler) for zero-vertex-overhead tangent-space normal mapping
float3 perturbNormal(float3 N, float3 P, float2 uv, float3 mapN) {
    float3 dp1 = ddx(P);
    float3 dp2 = ddy(P);
    float2 duv1 = ddx(uv);
    float2 duv2 = ddy(uv);
    float3 dp2perp = cross(dp2, N);
    float3 dp1perp = cross(N, dp1);
    float3 T = dp2perp * duv1.x + dp1perp * duv2.x;
    float3 B = dp2perp * duv1.y + dp1perp * duv2.y;
    float invmax = rsqrt(max(dot(T, T), dot(B, B)) + 1e-8);
    return normalize(T * (mapN.x * invmax) + B * (mapN.y * invmax) + N * mapN.z);
}

// World-space tri-planar texture sample (eliminates stretching on vertical 300m alpine cliffs!)
float3 sampleTriplanar(uint slot, float3 wp, float3 wts, float scale) {
    float3 cx = srgbToLinear(gTextures[NonUniformResourceIndex(slot)].Sample(gSamplers[0], wp.zy * scale).rgb);
    float3 cy = srgbToLinear(gTextures[NonUniformResourceIndex(slot)].Sample(gSamplers[0], wp.xz * scale).rgb);
    float3 cz = srgbToLinear(gTextures[NonUniformResourceIndex(slot)].Sample(gSamplers[0], wp.xy * scale).rgb);
    return cx * wts.x + cy * wts.y + cz * wts.z;
}

float3 sampleTriplanarNormal(uint slot, float3 wp, float3 wn, float3 wts, float scale, float strength) {
    float3 nx = gTextures[NonUniformResourceIndex(slot)].Sample(gSamplers[0], wp.zy * scale).xyz * 2.0 - 1.0;
    float3 ny = gTextures[NonUniformResourceIndex(slot)].Sample(gSamplers[0], wp.xz * scale).xyz * 2.0 - 1.0;
    float3 nz = gTextures[NonUniformResourceIndex(slot)].Sample(gSamplers[0], wp.xy * scale).xyz * 2.0 - 1.0;
    nx.xy *= strength; ny.xy *= strength; nz.xy *= strength;
    // Whiteout tri-planar world normal blend
    float3 wx = float3(nx.z * sign(wn.x), nx.y + wn.y, nx.x + wn.z);
    float3 wy = float3(ny.x + wn.x, ny.z * sign(wn.y), ny.y + wn.z);
    float3 wz = float3(nz.x + wn.x, nz.y + wn.y, nz.z * sign(wn.z));
    return normalize(wx * wts.x + wy * wts.y + wz * wts.z);
}

[shader("vertex")]
VsOut vs_main(uint vertex_id : SV_VertexID, uint inst_offset : SV_InstanceID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint inst_idx = (pc.visible_indices_bda != 0)
        ? ((uint*)pc.visible_indices_bda)[pc.base_instance + inst_offset]
        : (pc.base_instance + inst_offset);
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inst.material_idx];
    VertexData v = ((VertexData*)inst.vertex_bda)[vertex_id];

    // Barycentric-prefiltered SurfacePalette decode at vertex stage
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

    // 1. Unified GPU Skeletal Skinning (Characters + Hierarchical Skeletal Foliage Trees — zero WPO!)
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

    // 2. Animated waterfall wave ripples (water meshes only)
    if ((inst.flags & 2u) != 0u && (mat.extra_slots.w & 2u) == 0u) {
        float t = cam.camera_world_pos.w;
        float wave = sin(v.uv.y * 28.0 - t * 9.0 + v.uv.x * 6.0) * 0.045;
        local_pos += local_nrm * wave;
    }

    // 3. Optional Hull Backface Cartoon Outline extrusion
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
    o.lod_fade = 0xFFFF0000u;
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
    if (inp.lod_fade != 0xFFFF0000u && !coversLodDither(uint2(inp.clip_pos.xy), inp.lod_fade, inp.instance_idx)) {
        discard;
    }
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inp.mat_idx];
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float3 albedo = mat.base_color.rgb * inp.tint.rgb;
    float metallic = mat.pbr_params.x;
    float roughness = mat.pbr_params.y;
    uint shading = (uint)(mat.pbr_params.w + 0.5);
    bool alpine_biome = (mat.extra_slots.w & 2u) != 0u;
    float3 wn = normalize(inp.world_normal);
    float3 abs_wp = inp.world_pos + cam.camera_world_pos.xyz;

    // 1. Barycentric-prefiltered SurfacePalette OR Tri-Planar Alpine Terrain OR Standard PBR Texture + Normal + ARM
    if (shading == SHADING_TERRAIN && alpine_biome) {
        // Kovir / Witcher-4 style Tri-Planar Alpine Biome:
        // Steep Cliffs = Dramatic Dark Charcoal Basalt + Vivid Oxidized Crimson-Red Ironstone Strata
        // Flatter Benches, Gullies & High Ridges = Crisp Wind-Swept Alpine Snow
        // Lower Valley Slopes = Dark Evergreen Mossy Forest Floor & Snow Patches
        float3 tw = pow(abs(wn), 4.0);
        tw /= max(tw.x + tw.y + tw.z, 1e-4);

        float rock_scale = 0.048;
        float snow_scale = 0.060;
        float3 base_rock = (mat.tex_slots.x != 0xFFFFFFFFu)
            ? sampleTriplanar(mat.tex_slots.x, abs_wp, tw, rock_scale)
            : float3(0.11, 0.12, 0.14);
        float3 red_rock = (mat.extra_slots.y != 0xFFFFFFFFu)
            ? sampleTriplanar(mat.extra_slots.y, abs_wp, tw, 0.036) * float3(1.55, 0.24, 0.16)
            : float3(0.52, 0.07, 0.05);
        float3 snow_col = (mat.extra_slots.x != 0xFFFFFFFFu)
            ? sampleTriplanar(mat.extra_slots.x, abs_wp, tw, snow_scale)
            : float3(0.86, 0.90, 0.95);
        float3 forest_col = (mat.extra_slots.z != 0xFFFFFFFFu)
            ? sampleTriplanar(mat.extra_slots.z, abs_wp, tw, 0.075)
            : float3(0.08, 0.12, 0.07);

        // Multi-scale geological noise for Kovir oxidized crimson-red ironstone outcrops & snowy gullies
        float macro_n = fbm2(abs_wp.xz * 0.0024);
        float strata_n = fbm2(float2(abs_wp.x * 0.0045 - abs_wp.z * 0.0038, abs_wp.y * 0.018));
        float detail_n = fbm2(abs_wp.xz * 0.016);

        // Dark charcoal basalt rock contrasted with bold crimson-rust Kovir ironstone faces (signature East/NE crags!)
        float east_iron = smoothstep(-20.0, 220.0, abs_wp.x + macro_n * 160.0);
        float cliff_steep = 1.0 - smoothstep(0.46, 0.84, wn.y);
        float red_vein = saturate(smoothstep(0.24, 0.58, strata_n + east_iron * 0.52) * cliff_steep * smoothstep(32.0, 95.0, abs_wp.y));
        float3 dark_basalt = base_rock * float3(0.34, 0.38, 0.44);
        float3 rock_albedo = lerp(dark_basalt, red_rock * float3(1.18, 0.82, 0.78), red_vein * 0.94);

        // Forest needle floor beneath conifer slopes (y = 4..95m on walkable slopes)
        float forest_mask = smoothstep(0.58, 0.82, wn.y) * (1.0 - smoothstep(28.0, 96.0, abs_wp.y + (macro_n - 0.5) * 36.0));
        // Dark wet slate pebbles along immediate glacial shoreline (y = 0..2.8m)
        float shore_mask = (1.0 - smoothstep(0.0, 2.8, abs_wp.y)) * smoothstep(0.35, 0.75, wn.y);
        float3 ground_albedo = lerp(rock_albedo, forest_col * float3(0.48, 0.62, 0.42), forest_mask);
        ground_albedo = lerp(ground_albedo, dark_basalt * 0.72, shore_mask * 0.78);

        // Alpine Snow Accumulation: clings to flatter benches, peaks, gullies & village riverbank terraces,
        // shearing crisply off steep dark basalt & vivid crimson ironstone cliff walls (Witcher 4 Kovir look!)
        float alt_snow = smoothstep(45.0, 185.0, abs_wp.y + (macro_n - 0.5) * 52.0);
        float slope_thresh = lerp(0.86, 0.64, alt_snow);
        float snow_crag = smoothstep(slope_thresh - 0.08, slope_thresh + 0.09, wn.y + (detail_n - 0.5) * 0.28);
        // Valdrest snowy riverbank snow-blanket & drift patches around flat terraces (y = 2.5..24m)
        float valley_snow = smoothstep(0.80, 0.94, wn.y) * smoothstep(0.28, 0.62, detail_n + 0.16 * macro_n) * smoothstep(1.8, 5.5, abs_wp.y) * (1.0 - smoothstep(18.0, 42.0, abs_wp.y));
        float snow_mask = saturate(max(snow_crag * smoothstep(28.0, 66.0, abs_wp.y), valley_snow * 0.84));

        albedo = lerp(ground_albedo, snow_col * float3(0.92, 0.95, 1.00), snow_mask) * inp.tint.rgb;
        roughness = lerp(lerp(0.86, 0.72, red_vein), 0.34, snow_mask);
        metallic = 0.02;

        if (mat.tex_slots.z != 0xFFFFFFFFu) {
            float n_str = lerp(1.05, 0.24, snow_mask);
            wn = sampleTriplanarNormal(mat.tex_slots.z, abs_wp, wn, tw, rock_scale, n_str);
        }
    } else if (shading == SHADING_FOLIAGE && alpine_biome && mat.tex_slots.x == 0xFFFFFFFFu) {
        // Distant 3D Micro-Voxel Foliage Assembly shading:
        //   uv.x = precomputed 26-neighbor 3D volumetric AO in [0.24..1.0]
        //   uv.y = material class (0.0=bark, 0.5=evergreen conifer needle, 1.0=snow-dusted crown)
        float vox_ao = clamp(inp.uv.x, 0.22, 1.0);
        float vox_cls = saturate(inp.uv.y);
        float3 bark_c = float3(0.16, 0.11, 0.07);
        float3 pine_c = mat.base_color.rgb * inp.tint.rgb;
        float3 frost_c = lerp(pine_c * 1.25, float3(0.56, 0.64, 0.72), 0.52);
        float3 col = (vox_cls < 0.25)
            ? bark_c
            : lerp(pine_c, frost_c, smoothstep(0.72, 0.98, vox_cls));
        // Subtle world-space canopy variation so vast voxel forests never look repetitive
        float var_n = 0.86 + 0.28 * vnoise2(abs_wp.xz * 0.045);
        albedo = col * vox_ao * var_n;
        roughness = lerp(0.78, 0.48, smoothstep(0.72, 0.98, vox_cls));
        metallic = 0.0;
    } else if (mat.tex_slots.y != 0xFFFFFFFFu) {
        albedo *= inp.pal_albedo;
        roughness = clamp(inp.pal_rm.x, 0.06, 0.98);
        metallic = saturate(inp.pal_rm.y);
    } else {
        if (mat.tex_slots.x != 0xFFFFFFFFu) {
            float4 tex = gTextures[NonUniformResourceIndex(mat.tex_slots.x)].Sample(gSamplers[0], inp.uv);
            if (mat.pbr_params.z > 0.0 && tex.a < mat.pbr_params.z) {
                discard;
            }
            albedo *= srgbToLinear(tex.rgb);

            // UE5 SVT-style GPU Streaming Virtual Texture Feedback (subsampled 8×8 pixel grid -> near-zero atomic cost!)
            if (pc.feedback_bda != 0 && pc.outline_pass == 0u) {
                uint2 px = uint2(inp.clip_pos.xy);
                if (((px.x | px.y) & 7u) == 0u) {
                    float2 duv = max(abs(ddx(inp.uv)), abs(ddy(inp.uv))) * 1024.0;
                    uint req_mip = clamp(uint(floor(log2(max(max(duv.x, duv.y), 1.0)))), 0u, 4u);
                    uint2 tile = uint2(frac(inp.uv) * 4.0) & 3u; // 4×4 virtual 256px tiles per 1K texture
                    uint tile_key = ((mat.tex_slots.x & 0x3FFu) << 10u) | ((req_mip & 7u) << 4u) | (tile.y << 2u) | tile.x;
                    uint* fb = (uint*)pc.feedback_bda;
                    uint prev = 0;
                    InterlockedAdd(fb[10], 1u, prev);
                    fb[12u + (prev & 15u)] = tile_key;
                }
            }
        }
        if (mat.tex_slots.w != 0xFFFFFFFFu) {
            float4 orm = gTextures[NonUniformResourceIndex(mat.tex_slots.w)].Sample(gSamplers[0], inp.uv);
            albedo *= lerp(1.0, orm.r, 0.65);
            roughness = clamp(roughness * orm.g, 0.08, 0.98);
            metallic = saturate(metallic * orm.b);
        }
        if (mat.tex_slots.z != 0xFFFFFFFFu) {
            float3 nmap = gTextures[NonUniformResourceIndex(mat.tex_slots.z)].Sample(gSamplers[0], inp.uv).xyz * 2.0 - 1.0;
            wn = perturbNormal(wn, inp.world_pos, inp.uv, nmap);
        }
        // Subtle snow dusting on top surfaces of Alpine boulders / forts / cliffs when alpine_biome is set
        if (alpine_biome && shading == SHADING_PBR) {
            float top_snow = smoothstep(0.64, 0.88, wn.y) * smoothstep(2.0, 20.0, abs_wp.y);
            albedo = lerp(albedo, float3(0.84, 0.89, 0.95), top_snow * 0.72);
            roughness = lerp(roughness, 0.32, top_snow * 0.72);
        }
    }

    // 2. Water Shading (Glacial Alpine Fjord vs Citadel Cascade Waterfall)
    if (shading == SHADING_WATER) {
        float t = cam.camera_world_pos.w;
        if (alpine_biome) {
            // 6 non-axis-aligned analytical wave octaves for crisp sparkling glacial fjord ripples (zero grid seams!)
            float2 p = abs_wp.xz;
            float2 grad = float2(0.0, 0.0);
            float crest = 0.0;
            const float2 dirs[6] = {
                float2( 0.951,  0.309),
                float2( 0.383,  0.924),
                float2(-0.487,  0.873),
                float2(-0.876, -0.482),
                float2( 0.191, -0.982),
                float2( 0.793, -0.609)
            };
            const float freqs[6] = { 0.19, 0.31, 0.53, 0.89, 1.47, 2.35 };
            const float amps[6]  = { 0.055, 0.042, 0.032, 0.024, 0.017, 0.012 };
            const float speeds[6] = { 1.15, -1.45, 1.95, -2.25, 2.70, -3.10 };
            [unroll]
            for (int w = 0; w < 6; ++w) {
                float ph = dot(p, dirs[w]) * freqs[w] + t * speeds[w];
                float c = cos(ph);
                float s = sin(ph);
                grad += dirs[w] * (c * freqs[w] * amps[w]);
                crest += (0.5 + 0.5 * s) * amps[w];
            }
            // Fade high-frequency ripples smoothly at long distance to prevent shimmering
            float dist_fade = 1.0 / (1.0 + length(inp.world_pos) * 0.0022);
            wn = normalize(float3(-grad.x * 2.2 * dist_fade, 1.0, -grad.y * 2.2 * dist_fade));
            albedo = lerp(float3(0.012, 0.052, 0.078), float3(0.032, 0.115, 0.155), saturate(crest * 4.5));
            roughness = lerp(0.06, 0.14, 1.0 - dist_fade);
            metallic = 0.05;
        } else {
            float streak = sin(inp.uv.y * 42.0 - t * 11.0 + sin(inp.uv.x * 16.0) * 1.5);
            float foam = smoothstep(0.55, 0.95, streak) * 0.75;
            albedo = lerp(float3(0.03, 0.28, 0.34), float3(0.88, 0.95, 0.98), foam);
            roughness = lerp(0.08, 0.55, foam);
            metallic = 0.05;
        }
    }

    // Subtle stone micro-variation for non-alpine standard terrain
    if (shading == SHADING_TERRAIN && !alpine_biome) {
        float grid = sin(inp.world_pos.x * 1.8) * sin(inp.world_pos.z * 1.8);
        albedo *= (0.94 + 0.06 * grid);
    }

    // Emissive crystal orbs / warm village lanterns & hearth windows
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

    // Unjittered NDC motion vectors
    float2 cur_ndc = inp.cur_clip.xy / max(abs(inp.cur_clip.w), 1e-5) + cam.jitter_and_flags.xy;
    float2 prev_ndc = inp.prev_clip.xy / max(abs(inp.prev_clip.w), 1e-5);
    float2 vel = (cur_ndc - prev_ndc) * 0.5;

    // Tokuyoshi & Kaplanyan Geometric Specular AA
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
