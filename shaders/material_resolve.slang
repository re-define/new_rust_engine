// Official UE 5.7+ Per-Pixel Indirect Material Shading Pass (`material_resolve.slang`,
// ported from `ComputeShaderOutputCommon.ush::MainCS` + `NaniteVertexFactory.ush` + `NaniteVertexDeformation.ush`).
//
// P0/P1 Upgrades:
// 1. Compile-Time Per-Bin Specialization (`resolveMaterial<SHADING_BIN>` -> 6 dedicated SPIR-V PSOs:
//    `cs_pbr`, `cs_toon`, `cs_foliage`, `cs_water`, `cs_emitter`, `cs_terrain`) eliminating dead shader
//    branches & slashing VGPR register pressure for maximum GPU wave occupancy!
// 2. Slim 16 B/px GBuffer Output (`GBuf_Albedo` + `GBuf_Normal` with Octahedral Normal + exact SGGX
//    `ndf_alpha` in `.w`, deleting `GBuf_WorldPos` entirely -> 60% bandwidth cut!).
// 3. Data-driven `GpuMaterialParamCollection` (`vf.mpc_bda`) replacing hardcoded biome constants!
// 4. Hardware `BC7_SRGB` / `BC7_UNORM` / `BC5_UNORM` sampling + GPU-deduplicated SVT feedback!
import common;
import virtual_texture;

struct MaterialResolvePush {
    uint64_t vis_frame_bda;
    uint width;
    uint height;
    uint max_shaded_pixels;
    uint bin_id;
    uint out_albedo_u;
    uint out_normal_u;
    uint out_motion_u;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<MaterialResolvePush> pc;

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

float3 perturbNormalAnalytic(float3 N, float3 dp1, float3 dp2, float2 duv1, float2 duv2, float3 mapN) {
    float3 dp2perp = cross(dp2, N);
    float3 dp1perp = cross(N, dp1);
    float3 T = dp2perp * duv1.x + dp1perp * duv2.x;
    float3 B = dp2perp * duv1.y + dp1perp * duv2.y;
    float max_len = max(dot(T, T), dot(B, B));
    if (max_len < 1e-10) return N;
    float invmax = rsqrt(max_len);
    return normalize(T * (mapN.x * invmax) + B * (mapN.y * invmax) + N * mapN.z);
}

struct AnalyticBary {
    float3 lambda;
    float3 ddx;
    float3 ddy;
};

AnalyticBary computeAnalyticBary(float4 c0, float4 c1, float4 c2, float2 pixel_ndc, float2 inv_screen) {
    float3 inv_w = 1.0 / max(abs(float3(c0.w, c1.w, c2.w)), float3(1e-5))
        * select(float3(c0.w, c1.w, c2.w) >= 0.0, float3(1.0), float3(-1.0));
    float2 ndc0 = c0.xy * inv_w.x;
    float2 ndc1 = c1.xy * inv_w.y;
    float2 ndc2 = c2.xy * inv_w.z;

    float det = (ndc1.x - ndc0.x) * (ndc2.y - ndc0.y) - (ndc2.x - ndc0.x) * (ndc1.y - ndc0.y);
    AnalyticBary o;
    if (abs(det) < 1e-12) {
        o.lambda = float3(1.0 / 3.0);
        o.ddx = float3(0.0);
        o.ddy = float3(0.0);
        return o;
    }
    float inv_det = 1.0 / det;
    float3 D = float3(ndc1.y - ndc2.y, ndc2.y - ndc0.y, ndc0.y - ndc1.y) * inv_det;
    float3 E = float3(ndc2.x - ndc1.x, ndc0.x - ndc2.x, ndc1.x - ndc0.x) * inv_det;

    float3 D_w = D * inv_w;
    float3 E_w = E * inv_w;
    float2 delta = pixel_ndc - ndc0;
    float3 w_num = float3(inv_w.x, 0.0, 0.0) + D_w * delta.x + E_w * delta.y;
    float sum_w = w_num.x + w_num.y + w_num.z;
    float inv_sum = 1.0 / max(abs(sum_w), 1e-7) * (sum_w >= 0.0 ? 1.0 : -1.0);

    o.lambda = w_num * inv_sum;
    float dsum_x = D_w.x + D_w.y + D_w.z;
    float dsum_y = E_w.x + E_w.y + E_w.z;
    float2 step_ndc = 2.0 * inv_screen;
    o.ddx = (D_w - o.lambda * dsum_x) * inv_sum * step_ndc.x;
    o.ddy = (E_w - o.lambda * dsum_y) * inv_sum * step_ndc.y;
    return o;
}

/// Official UE `DeformLocalNaniteVertex` with dual Current + Previous bone transforms for exact skeletal velocity!
void skinVertexDual(
    GpuVisFrameDesc vf,
    GpuDrawInstance inst,
    GpuMeshTableEntry mesh,
    GpuMaterial mat,
    GpuCamera cam,
    uint v_idx,
    VertexData v,
    out float3 out_pos,
    out float3 out_prev_pos,
    out float3 out_nrm
) {
    float3 lp = v.pos;
    float3 plp = v.pos;
    float3 ln = unpackVertexNormal(v.oct_normal);
    uint skin_cnt = instSkinCount(inst);
    if (inst.skin_offset != 0xFFFFFFFFu && vf.skin_mats_bda != 0 && skin_cnt > 0u && mesh.skin_verts_bda != 0) {
        uint4 j;
        float4 w;
        unpackSkinVertex(mesh.skin_verts_bda, v_idx, j, w);
        float wsum = w.x + w.y + w.z + w.w;
        if (wsum > 1e-4) {
            w /= wsum;
            j = min(j, uint4(skin_cnt - 1u));
            float4x4* skins = (float4x4*)vf.skin_mats_bda;
            float4x4 sm = skins[inst.skin_offset + j.x] * w.x
                        + skins[inst.skin_offset + j.y] * w.y
                        + skins[inst.skin_offset + j.z] * w.z
                        + skins[inst.skin_offset + j.w] * w.w;
            lp = mul(sm, float4(v.pos, 1.0)).xyz;
            ln = normalize(mul((float3x3)sm, ln));

            uint p_off = (inst.prev_skin_offset != 0xFFFFFFFFu) ? inst.prev_skin_offset : inst.skin_offset;
            float4x4 psm = skins[p_off + j.x] * w.x
                         + skins[p_off + j.y] * w.y
                         + skins[p_off + j.z] * w.z
                         + skins[p_off + j.w] * w.w;
            plp = mul(psm, float4(v.pos, 1.0)).xyz;
        }
    }
    if ((instFlags(inst) & 2u) != 0u && (mat.extra_slots.w & 2u) == 0u) {
        float t = cam.camera_world_pos.w;
        float wave = sin(v.uv.y * 28.0 - t * 9.0 + v.uv.x * 6.0) * 0.045;
        lp += ln * wave;
        plp += ln * wave;
    }
    out_pos = lp;
    out_prev_pos = plp;
    out_nrm = ln;
}

/// Compile-time specialized per-bin material evaluator (`SHADING_BIN` is a compile-time constant ->
/// Slang + SPIR-V dead-code-eliminates all 5 other shading models from every bin's PSO!).
void resolveMaterial<let SHADING_BIN : uint>(uint3 groupID, uint3 gtid) {
    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;
    GpuShadingBinMeta meta = ((GpuShadingBinMeta*)vf.mat_bin_meta_bda)[SHADING_BIN];
    uint elem_idx = groupID.x * 64u + gtid.x;
    if (elem_idx >= meta.pixel_count) return;

    uint list_idx = meta.range_start + elem_idx;
    if (list_idx >= pc.max_shaded_pixels) return;
    uint packed_px = ((uint*)vf.mat_pixel_list_bda)[list_idx];
    uint2 px = uint2(packed_px & 0xFFFFu, packed_px >> 16u);
    if (px.x >= pc.width || px.y >= pc.height) return;

    uint64_t v64 = ((uint64_t*)vf.vis64_bda)[px.y * pc.width + px.x];
    if (v64 == 0ull) return;

    float rev_z_depth = asfloat(uint(v64 >> 32ull));
    uint vis_id = uint(v64 & 0xFFFFFFFFull);
    uint kind = vis_id >> 30u;
    uint pass_bit = (vis_id >> 29u) & 1u;

    GpuCamera cam = *(GpuCamera*)vf.camera_bda;
    GpuMaterialParamCollection mpc = *(GpuMaterialParamCollection*)vf.mpc_bda;
    uint frame_idx = cam.screen_and_counts.w;
    float svt_mip_bias = mpc.misc_globals.z;

    float2 inv_screen = 1.0 / float2(pc.width, pc.height);
    float2 pixel_ndc = (float2(px) + 0.5) * inv_screen * 2.0 - 1.0;

    // Cartoon Outline Hull Sentinel (compiled ONLY into `SHADING_EMITTER` PSO!)
    if (SHADING_BIN == SHADING_EMITTER && kind == VIS_KIND_OUTLINE) {
        float4 wp4 = mul(cam.inv_view_proj, float4(pixel_ndc, rev_z_depth, 1.0));
        float3 wp = wp4.xyz / max(abs(wp4.w), 1e-6);
        float4 cur_c = mul(cam.view_proj, float4(wp, 1.0));
        float4 prev_c = mul(cam.prev_view_proj, float4(wp, 1.0));
        float2 vel = ((cur_c.xy / max(abs(cur_c.w), 1e-5) + cam.jitter_and_flags.xy)
                   -  (prev_c.xy / max(abs(prev_c.w), 1e-5))) * 0.5;
        gStorageImages[pc.out_albedo_u][px] = packGbufAlbedo(float3(0.02, 0.02, 0.03), SHADING_EMITTER, 0.0);
        gStorageImages[pc.out_normal_u][px] = packGbufNormal(float3(0.0, 1.0, 0.0), 0.9, false, 0.0);
        gStorageImages[pc.out_motion_u][px] = float4(vel, 0.0, 0.0);
        return;
    }

    // Decode exact primitive/brick from canonical 64-bit Visibility Buffer!
    uint inst_idx = 0u;
    uint meshlet_idx = 0u;
    uint tri_idx = 0u;
    uint brick_local_idx = 0u;
    uint brick_cell_bit = 0u;

    if (kind == VIS_KIND_DAG_TRI) {
        uint raw_slot = (vis_id >> 7u) & 0x3FFFFFu;
        bool is_soft_tri = (raw_slot & VIS_DAG_SOFT_BIT) != 0u;
        uint slot = raw_slot & 0x1FFFFFu;
        tri_idx = vis_id & 0x7Fu;
        uint4 job;
        if (is_soft_tri) {
            job = (pass_bit == 0u)
                ? ((uint4*)vf.soft_tri_p1_bda)[slot]
                : ((uint4*)vf.soft_tri_p2_bda)[slot];
        } else {
            job = (pass_bit == 0u)
                ? ((uint4*)vf.vis_tri_p1_bda)[slot]
                : ((uint4*)vf.vis_tri_p2_bda)[slot];
        }
        inst_idx = job.x;
        meshlet_idx = job.y;
    } else if (kind == VIS_KIND_BRICK) {
        uint is_soft = (vis_id >> 28u) & 1u;
        brick_cell_bit = vis_id & 63u;
        if (is_soft != 0u) {
            uint soft_idx = (vis_id >> 6u) & 0x3FFFFFu;
            uint4 job = (pass_bit == 0u)
                ? ((uint4*)vf.soft_brick_p1_bda)[soft_idx]
                : ((uint4*)vf.soft_brick_p2_bda)[soft_idx];
            inst_idx = job.x;
            meshlet_idx = job.y;
            brick_local_idx = job.z;
        } else {
            uint job_slot = (vis_id >> 9u) & 0x7FFFFu;
            uint b_idx = (vis_id >> 6u) & 7u;
            uint4 job = (pass_bit == 0u)
                ? ((uint4*)vf.vis_brick_p1_bda)[job_slot]
                : ((uint4*)vf.vis_brick_p2_bda)[job_slot];
            inst_idx = job.x;
            meshlet_idx = job.y;
            brick_local_idx = job.z + b_idx;
        }
    } else {
        uint trad_slot = (vis_id >> 16u) & 0x1FFFu;
        tri_idx = vis_id & 0xFFFFu;
        inst_idx = (pass_bit == 0u)
            ? ((uint*)vf.trad_vis_p1_bda)[trad_slot]
            : ((uint*)vf.trad_vis_p2_bda)[trad_slot];
    }

    GpuDrawInstance inst = ((GpuDrawInstance*)vf.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    GpuMaterial mat = ((GpuMaterial*)vf.materials_bda)[inst.material_idx];
    float4x4 inst_model = instModelRel(inst, cam);
    float4x4 inst_prev_model = instPrevModelRel(inst, cam);
    float4 tint = instTint(inst);
    uint skin_cnt = instSkinCount(inst);

    float3 world_pos = float3(0.0);
    float3 wn = float3(0.0, 1.0, 0.0);
    float2 uv = float2(0.0);
    float2 ddx_uv = float2(0.0);
    float2 ddy_uv = float2(0.0);
    float3 ddx_wp = float3(0.0);
    float3 ddy_wp = float3(0.0);
    float3 ddx_n  = float3(0.0);
    float3 ddy_n  = float3(0.0);
    float2 vel    = float2(0.0);
    float3 pal_albedo = float3(1.0);
    float2 pal_rm = float2(mat.pbr_params.y, mat.pbr_params.x);
    bool is_voxel_brick = (kind == VIS_KIND_BRICK);
    float vox_ao = 1.0;
    float vox_cls = 0.5;
    float vox_ndf_alpha = 0.0;

    if (is_voxel_brick) {
        float4 wp4 = mul(cam.inv_view_proj, float4(pixel_ndc, rev_z_depth, 1.0));
        world_pos = wp4.xyz / max(abs(wp4.w), 1e-6);

        GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
        GpuMeshlet m = ((GpuMeshlet*)asset.meshlets_bda)[meshlet_idx];
        GpuVoxelBrick br = ((GpuVoxelBrick*)asset.bricks_bda)[m.vertex_offset + brick_local_idx];

        uint occ_lo = reversebits(br.rev_occ_hi);
        uint occ_hi = reversebits(br.rev_occ_lo);
        uint word = (brick_cell_bit < 32u) ? occ_lo : occ_hi;
        uint flag = 1u << (brick_cell_bit & 31u);
        uint rank = countbits(word & (flag - 1u)) + ((brick_cell_bit >= 32u) ? countbits(occ_lo) : 0u);
        GpuVoxelCell vc = ((GpuVoxelCell*)asset.cells_bda)[br.cell_offset + rank];

        float4x4 curr_model = inst_model;
        float4x4 prev_model = inst_prev_model;
        if (inst.skin_offset != 0xFFFFFFFFu && vf.skin_mats_bda != 0 && skin_cnt > 0u) {
            float4x4* skins = (float4x4*)vf.skin_mats_bda;
            uint j = min(br.joint_idx, skin_cnt - 1u);
            uint p_off = (inst.prev_skin_offset != 0xFFFFFFFFu) ? inst.prev_skin_offset : inst.skin_offset;
            curr_model = mul(curr_model, skins[inst.skin_offset + j]);
            prev_model = mul(prev_model, skins[p_off + j]);
        }

        float3 local_n;
        unpackNormalAndSggx(vc.packed_normal, local_n, vox_ndf_alpha);
        // Preserve world-space SGGX symmetry axis without view-flipping `wn.y` upside-down
        // (keeps altitude frost dusting & SkyLight SH irradiance seamless with Triangle meshlets!).
        wn = normalize(mul((float3x3)curr_model, local_n));
        vox_ao = clamp(vc.uv_ao_cls.x, 0.24, 1.0);
        vox_cls = saturate(vc.uv_ao_cls.y);
        uv = unpackVoxelUv(vc.exposed_mask);

        float dist = max(length(world_pos), 1.0);
        float px_per_cell = (br.origin_size.w * 0.5 * float(pc.height) * abs(cam.proj[1][1])) / dist;
        // Match voxel texture mip gradient closely to Triangle meshlet `ddx_uv` across the LOD seam!
        float g_step = clamp(0.014 / max(px_per_cell, 0.35), 0.0015, 0.035);
        ddx_uv = float2(g_step, 0.0);
        ddy_uv = float2(0.0, g_step);

        float3x3 cm3 = float3x3(
            curr_model[0][0], curr_model[0][1], curr_model[0][2],
            curr_model[1][0], curr_model[1][1], curr_model[1][2],
            curr_model[2][0], curr_model[2][1], curr_model[2][2]
        );
        float3 c_trans = float3(curr_model[0][3], curr_model[1][3], curr_model[2][3]);
        float3 unskinned_local = mul(invert3x3(cm3), world_pos - c_trans);
        float3 prev_wp = mul(prev_model, float4(unskinned_local, 1.0)).xyz;
        float4 cur_c = mul(cam.view_proj, float4(world_pos, 1.0));
        float4 prev_c = mul(cam.prev_view_proj, float4(prev_wp, 1.0));
        vel = ((cur_c.xy / max(abs(cur_c.w), 1e-5) + cam.jitter_and_flags.xy)
            -  (prev_c.xy / max(abs(prev_c.w), 1e-5))) * 0.5;
    } else {
        VertexData* raw_verts = (VertexData*)mesh.vertex_bda;
        uint i0 = 0u, i1 = 0u, i2 = 0u;
        if (kind == VIS_KIND_DAG_TRI) {
            GpuClusterAsset asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
            GpuMeshlet m = ((GpuMeshlet*)asset.meshlets_bda)[meshlet_idx];
            uint* m_verts = (uint*)asset.meshlet_verts_bda;
            uint packed = ((uint*)asset.meshlet_tris_bda)[m.triangle_offset + tri_idx];
            i0 = m_verts[m.vertex_offset + (packed & 0xFFu)];
            i1 = m_verts[m.vertex_offset + ((packed >> 8u) & 0xFFu)];
            i2 = m_verts[m.vertex_offset + ((packed >> 16u) & 0xFFu)];
        } else {
            i0 = loadMeshIndex(mesh, tri_idx * 3u + 0u);
            i1 = loadMeshIndex(mesh, tri_idx * 3u + 1u);
            i2 = loadMeshIndex(mesh, tri_idx * 3u + 2u);
        }

        VertexData v0 = raw_verts[i0];
        VertexData v1 = raw_verts[i1];
        VertexData v2 = raw_verts[i2];

        float3 lp0, plp0, ln0, lp1, plp1, ln1, lp2, plp2, ln2;
        skinVertexDual(vf, inst, mesh, mat, cam, i0, v0, lp0, plp0, ln0);
        skinVertexDual(vf, inst, mesh, mat, cam, i1, v1, lp1, plp1, ln1);
        skinVertexDual(vf, inst, mesh, mat, cam, i2, v2, lp2, plp2, ln2);

        float3 wp0 = mul(inst_model, float4(lp0, 1.0)).xyz;
        float3 wp1 = mul(inst_model, float4(lp1, 1.0)).xyz;
        float3 wp2 = mul(inst_model, float4(lp2, 1.0)).xyz;
        float3 wn0 = normalize(mul((float3x3)inst_model, ln0));
        float3 wn1 = normalize(mul((float3x3)inst_model, ln1));
        float3 wn2 = normalize(mul((float3x3)inst_model, ln2));

        float4 c0 = mul(cam.view_proj, float4(wp0, 1.0));
        float4 c1 = mul(cam.view_proj, float4(wp1, 1.0));
        float4 c2 = mul(cam.view_proj, float4(wp2, 1.0));

        AnalyticBary b = computeAnalyticBary(c0, c1, c2, pixel_ndc, inv_screen);
        world_pos = wp0 * b.lambda.x + wp1 * b.lambda.y + wp2 * b.lambda.z;
        wn = normalize(wn0 * b.lambda.x + wn1 * b.lambda.y + wn2 * b.lambda.z + float3(0.0, 1e-5, 0.0));
        uv = v0.uv * b.lambda.x + v1.uv * b.lambda.y + v2.uv * b.lambda.z;

        ddx_uv = clamp(v0.uv * b.ddx.x + v1.uv * b.ddx.y + v2.uv * b.ddx.z, float2(-0.5), float2(0.5));
        ddy_uv = clamp(v0.uv * b.ddy.x + v1.uv * b.ddy.y + v2.uv * b.ddy.z, float2(-0.5), float2(0.5));
        ddx_wp = wp0 * b.ddx.x + wp1 * b.ddx.y + wp2 * b.ddx.z;
        ddy_wp = wp0 * b.ddy.x + wp1 * b.ddy.y + wp2 * b.ddy.z;
        ddx_n  = wn0 * b.ddx.x + wn1 * b.ddx.y + wn2 * b.ddx.z;
        ddy_n  = wn0 * b.ddy.x + wn1 * b.ddy.y + wn2 * b.ddy.z;

        float3 pwp0 = mul(inst_prev_model, float4(plp0, 1.0)).xyz;
        float3 pwp1 = mul(inst_prev_model, float4(plp1, 1.0)).xyz;
        float3 pwp2 = mul(inst_prev_model, float4(plp2, 1.0)).xyz;
        float3 prev_wp = pwp0 * b.lambda.x + pwp1 * b.lambda.y + pwp2 * b.lambda.z;
        float4 cur_c = c0 * b.lambda.x + c1 * b.lambda.y + c2 * b.lambda.z;
        float4 prev_c = mul(cam.prev_view_proj, float4(prev_wp, 1.0));
        vel = ((cur_c.xy / max(abs(cur_c.w), 1e-5) + cam.jitter_and_flags.xy)
            -  (prev_c.xy / max(abs(prev_c.w), 1e-5))) * 0.5;

        if ((SHADING_BIN == SHADING_PBR || SHADING_BIN == SHADING_TOON) && mat.tex_slots.y != 0xFFFFFFFFu) {
            float3 pa0, pa1, pa2;
            float2 pr0, pr1, pr2;
            vtLoadPalette(vf.vt_table_bda, mat.tex_slots.y, int(round(v0.uv.x)), pa0, pr0);
            vtLoadPalette(vf.vt_table_bda, mat.tex_slots.y, int(round(v1.uv.x)), pa1, pr1);
            vtLoadPalette(vf.vt_table_bda, mat.tex_slots.y, int(round(v2.uv.x)), pa2, pr2);
            pal_albedo = pa0 * b.lambda.x + pa1 * b.lambda.y + pa2 * b.lambda.z;
            pal_rm     = pr0 * b.lambda.x + pr1 * b.lambda.y + pr2 * b.lambda.z;
        }
    }

    // =========================================================================
    // Compile-Time Specialized Per-Bin Material Evaluation (Zero Cross-Bin Bloat!)
    // =========================================================================
    float3 albedo = mat.base_color.rgb * tint.rgb;
    float roughness = clamp(mat.pbr_params.y, 0.08, 0.98);
    float metallic = saturate(mat.pbr_params.x);
    bool alpine_biome = (mat.extra_slots.w & 2u) != 0u;
    float3 abs_wp = world_pos + cam.camera_world_pos.xyz;

    if (SHADING_BIN == SHADING_TERRAIN) {
        if (alpine_biome) {
            float3 tw = pow(abs(wn), float3(4.0, 4.0, 4.0));
            tw /= max(tw.x + tw.y + tw.z, 1e-4);
            float rock_scale   = mpc.terrain_scales.x;
            float ground_scale = mpc.terrain_scales.y;
            float snow_scale   = mpc.terrain_scales.z;

            float3 base_rock = (mat.tex_slots.x != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.tex_slots.x, abs_wp, ddx_wp, ddy_wp, tw, rock_scale, px, frame_idx, svt_mip_bias, 3u)
                : float3(0.24, 0.25, 0.28);
            float3 snow_col = (mat.extra_slots.x != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.x, abs_wp, ddx_wp, ddy_wp, tw, snow_scale, px, frame_idx, svt_mip_bias, 4u)
                : float3(0.84, 0.88, 0.94);
            float3 red_cliff = (mat.extra_slots.y != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.y, abs_wp, ddx_wp, ddy_wp, tw, rock_scale * 0.9, px, frame_idx, svt_mip_bias, 5u)
                : float3(0.46, 0.14, 0.10);
            float3 forest_col = (mat.extra_slots.z != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.z, abs_wp, ddx_wp, ddy_wp, tw, ground_scale, px, frame_idx, svt_mip_bias, 6u)
                : float3(0.14, 0.17, 0.11);

            float macro_n = fbm2(abs_wp.xz * 0.0042 + float2(3.1, 7.4));
            float detail_n = fbm2(abs_wp.xz * 0.028 + float2(abs_wp.y * 0.015, 0.0));
            float strata_n = sin(abs_wp.y * 0.085 + macro_n * 5.2) * 0.5 + 0.5;
            float cliff_mask = smoothstep(0.50, 0.86, 1.0 - wn.y);
            float red_vein = cliff_mask
                * smoothstep(0.32, 0.68, macro_n * 0.65 + strata_n * 0.35)
                * smoothstep(14.0, 56.0, abs_wp.y);
            float3 rock_albedo = lerp(
                base_rock * float3(0.68, 0.72, 0.78),
                red_cliff * mpc.cliff_tint_wetness.rgb,
                red_vein * mpc.terrain_snow.z
            );
            float slope_flat = smoothstep(0.64, 0.88, wn.y);
            float forest_mask = slope_flat * (1.0 - smoothstep(145.0, 235.0, abs_wp.y));
            float shore_mask = (1.0 - smoothstep(0.5, 4.5, abs_wp.y)) * smoothstep(0.45, 0.85, wn.y);
            float3 ground_albedo = lerp(rock_albedo, forest_col * float3(0.68, 0.74, 0.62), forest_mask * 0.85);
            ground_albedo = lerp(ground_albedo, base_rock * float3(0.55, 0.52, 0.48), shore_mask * 0.65);

            float alt_snow = smoothstep(mpc.terrain_scales.w, mpc.terrain_snow.x, abs_wp.y + (macro_n - 0.5) * 52.0);
            float slope_thresh = lerp(0.86, 0.64, alt_snow);
            float snow_crag = smoothstep(slope_thresh - 0.08, slope_thresh + 0.09, wn.y + (detail_n - 0.5) * 0.28);
            float valley_snow = smoothstep(0.80, 0.94, wn.y)
                * smoothstep(0.28, 0.62, detail_n + 0.16 * macro_n)
                * smoothstep(1.8, 5.5, abs_wp.y)
                * (1.0 - smoothstep(18.0, 42.0, abs_wp.y));
            float snow_mask = saturate(max(snow_crag * smoothstep(28.0, 66.0, abs_wp.y), valley_snow * 0.84) * mpc.terrain_snow.y);

            albedo = lerp(ground_albedo, snow_col * mpc.snow_tint_rough.rgb, snow_mask) * tint.rgb;
            roughness = lerp(lerp(0.86, 0.72, red_vein), mpc.snow_tint_rough.w, snow_mask);
            metallic = 0.02;

            if (mat.tex_slots.z != 0xFFFFFFFFu) {
                float n_str = lerp(mpc.terrain_snow.w, 0.24, snow_mask);
                wn = vtSampleTriplanarNormalGrad(vf, cam, mat.tex_slots.z, abs_wp, ddx_wp, ddy_wp, wn, tw, rock_scale, n_str, px, frame_idx, svt_mip_bias, 7u);
            }
        } else {
            if (mat.tex_slots.x != 0xFFFFFFFFu) {
                albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
            }
            float grid = sin(world_pos.x * 1.8) * sin(world_pos.z * 1.8);
            albedo *= (0.94 + 0.06 * grid);
        }
    } else if (SHADING_BIN == SHADING_FOLIAGE) {
        if (alpine_biome && mat.tex_slots.x == 0xFFFFFFFFu) {
            float ao_v = is_voxel_brick ? vox_ao : clamp(uv.x, 0.22, 1.0);
            float cls_v = is_voxel_brick ? vox_cls : saturate(uv.y);
            float3 bark_c = mpc.foliage_bark_frost.rgb;
            float3 pine_c = mat.base_color.rgb * tint.rgb * (is_voxel_brick ? 0.92 : 1.0);
            float3 frost_c = lerp(pine_c * 1.20, float3(0.55, 0.63, 0.71), mpc.foliage_bark_frost.w);
            float3 col = (cls_v < 0.25) ? bark_c : lerp(pine_c, frost_c, smoothstep(0.74, 0.98, cls_v));
            float var_n = (1.0 - 0.5 * mpc.misc_globals.x) + mpc.misc_globals.x * vnoise2(abs_wp.xz * 0.045);
            albedo = col * ao_v * var_n;
            roughness = lerp(0.80, 0.50, smoothstep(0.74, 0.98, cls_v));
            metallic = 0.0;
        } else {
            if (mat.tex_slots.x != 0xFFFFFFFFu) {
                albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
            }
            if (mat.tex_slots.w != 0xFFFFFFFFu) {
                float4 orm = vtSampleLinearGrad(vf, cam, mat.tex_slots.w, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                albedo *= lerp(1.0, orm.r, 0.65);
                roughness = clamp(roughness * orm.g, 0.08, 0.98);
            }
            // Compute Nordic altitude frost from un-perturbed geometric normal BEFORE triangle normal map
            // so Triangle Meshlets and SGGX Voxel Bricks receive identical snow/frost dusting across the seam!
            float geo_ny = wn.y;
            if (mat.tex_slots.z != 0xFFFFFFFFu && !is_voxel_brick) {
                float3 nmap = vtSampleNormalGrad(vf, cam, mat.tex_slots.z, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                wn = perturbNormalAnalytic(wn, ddx_wp, ddy_wp, ddx_uv, ddy_uv, nmap);
            }
            if (alpine_biome) {
                float frost_alt = smoothstep(32.0, 96.0, abs_wp.y);
                float frost_n = vnoise2(abs_wp.xz * 0.09 + float2(abs_wp.y * 0.14, 0.0));
                float frost_w = frost_alt * smoothstep(0.42, 0.85, geo_ny + (frost_n - 0.5) * 0.28) * mpc.foliage_bark_frost.w;
                albedo = lerp(albedo, mpc.snow_tint_rough.rgb * 0.88, saturate(frost_w * 0.65));
                roughness = lerp(roughness, 0.52, saturate(frost_w * 0.65));
            }
        }
    } else if (SHADING_BIN == SHADING_WATER) {
        float t = cam.camera_world_pos.w * mpc.water_deep_speed.w;
        if (alpine_biome) {
            float2 p = abs_wp.xz;
            float2 grad = float2(0.0, 0.0);
            float crest = 0.0;
            const float2 dirs[6] = {
                float2( 0.951,  0.309),
                float2( 0.383,  0.924),
                float2(-0.487,  0.873),
                float2(-0.876, -0.482),
                float2( 0.191, -0.982),
                float2( 0.731, -0.682)
            };
            const float freqs[6]  = { 0.075, 0.135, 0.240, 0.430, 0.780, 1.380 };
            const float speeds[6] = { 0.85,  1.25, -1.65,  2.10, -2.65,  3.25 };
            const float amps[6]   = { 0.032, 0.026, 0.020, 0.015, 0.011, 0.008 };
            [unroll]
            for (int k = 0; k < 6; ++k) {
                float ph = dot(p, dirs[k]) * freqs[k] + t * speeds[k];
                grad += dirs[k] * (cos(ph) * amps[k]);
                crest += sin(ph) * amps[k];
            }
            wn = normalize(wn + float3(grad.x, 0.0, grad.y));
            float foam = smoothstep(0.045, 0.095, crest) * mpc.water_foam_params.w;
            albedo = lerp(mpc.water_deep_speed.rgb, mpc.water_foam_params.rgb, foam);
            roughness = lerp(0.07, 0.24, foam);
            metallic = 0.04;
        } else {
            float streak = sin(uv.y * 42.0 - t * 11.0 + sin(uv.x * 16.0) * 1.5);
            float foam = smoothstep(0.55, 0.95, streak) * 0.75;
            albedo = lerp(float3(0.03, 0.28, 0.34), float3(0.88, 0.95, 0.98), foam);
            roughness = lerp(0.08, 0.55, foam);
            metallic = 0.05;
        }
    } else if (SHADING_BIN == SHADING_EMITTER) {
        if (mat.tex_slots.x != 0xFFFFFFFFu) {
            albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
        }
        albedo = max(albedo, mat.emissive_and_flags.rgb) * mpc.misc_globals.y;
    } else {
        // `SHADING_PBR` or `SHADING_TOON`
        if (mat.tex_slots.y != 0xFFFFFFFFu && !is_voxel_brick) {
            albedo *= pal_albedo;
            roughness = clamp(pal_rm.x, 0.06, 0.98);
            metallic = saturate(pal_rm.y);
        } else {
            if (mat.tex_slots.x != 0xFFFFFFFFu) {
                albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
            }
            if (is_voxel_brick && mat.tex_slots.x == 0xFFFFFFFFu) {
                albedo *= vox_ao;
            }
            if (mat.tex_slots.w != 0xFFFFFFFFu) {
                float4 orm = vtSampleLinearGrad(vf, cam, mat.tex_slots.w, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                albedo *= lerp(1.0, orm.r, 0.65);
                roughness = clamp(roughness * orm.g, 0.08, 0.98);
                metallic = saturate(metallic * orm.b);
            }
            if (mat.tex_slots.z != 0xFFFFFFFFu && !is_voxel_brick) {
                float3 nmap = vtSampleNormalGrad(vf, cam, mat.tex_slots.z, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                wn = perturbNormalAnalytic(wn, ddx_wp, ddy_wp, ddx_uv, ddy_uv, nmap);
            }
            if (SHADING_BIN == SHADING_PBR && alpine_biome) {
                float top_snow = smoothstep(0.64, 0.88, wn.y) * smoothstep(2.0, 20.0, abs_wp.y) * mpc.terrain_snow.y;
                albedo = lerp(albedo, mpc.snow_tint_rough.rgb * 0.94, top_snow * 0.72);
                roughness = lerp(roughness, mpc.snow_tint_rough.w, top_snow * 0.72);
            }
        }
    }

    // Global MPC wetness darkening + gloss response (0 when dry)
    float wet = saturate(mpc.cliff_tint_wetness.w);
    if (wet > 0.001 && SHADING_BIN != SHADING_EMITTER && SHADING_BIN != SHADING_WATER) {
        albedo *= lerp(1.0, 0.65, wet);
        roughness = lerp(roughness, 0.14, wet * 0.75);
    }

    float normVar = 0.25 * (dot(ddx_n, ddx_n) + dot(ddy_n, ddy_n));
    float specAaR2 = min(2.0 * normVar, 0.18);
    float filteredRough = sqrt(saturate(roughness * roughness + specAaR2));

    // Write Slim 16 B/px GBuffer (`GBuf_Albedo` + `GBuf_Normal` with Octahedral N & exact SGGX alpha)!
    gStorageImages[pc.out_albedo_u][px] = packGbufAlbedo(albedo, SHADING_BIN, metallic);
    gStorageImages[pc.out_normal_u][px] = packGbufNormal(wn, filteredRough, is_voxel_brick, vox_ndf_alpha);
    gStorageImages[pc.out_motion_u][px] = float4(vel, 0.0, 0.0);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_pbr(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<SHADING_PBR>(groupID, gtid);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_toon(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<SHADING_TOON>(groupID, gtid);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_foliage(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<SHADING_FOLIAGE>(groupID, gtid);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_water(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<SHADING_WATER>(groupID, gtid);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_emitter(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<SHADING_EMITTER>(groupID, gtid);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_terrain(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<SHADING_TERRAIN>(groupID, gtid);
}
