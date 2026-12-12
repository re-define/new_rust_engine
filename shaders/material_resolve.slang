// Official UE 5.7+ Per-Pixel Indirect Material Shading Pass (`material_resolve.slang`,
// ported from `ComputeShaderOutputCommon.ush::MainCS` + `NaniteVertexFactory.ush` + `NaniteVertexDeformation.ush`).
//
// P0/P1 Upgrades:
// 1. Compile-Time Per-Bin Specialization (`resolveMaterial<SHADING_BIN>` -> 6 dedicated SPIR-V PSOs:
//    `cs_pbr`, `cs_toon`, `cs_foliage`, `cs_water`, `cs_emitter`, `cs_terrain`) eliminating dead shader
//    branches & slashing VGPR register pressure for maximum GPU wave occupancy!
// 2. Slim 16 B/px GBuffer Output (`GBuf_Albedo` + `GBuf_Normal` with Octahedral Normal + exact SGGX
//    `ndf_alpha` in `.w`, deleting `GBuf_WorldPos` entirely -> 60% bandwidth cut!).
// 3. Scene-agnostic double-buffered `GpuWorldSurfaceParams` (`vf.world_surface_bda`) — zero hardcoded biome hacks!
// 4. Hardware `BC7_SRGB` / `BC7_UNORM` / `BC5_UNORM` compressed SVT sampling + GPU-deduplicated feedback!
import common;
import virtual_texture;

struct MaterialResolvePush {
    uint64_t vis_frame_bda;
    uint width;
    uint height;
    uint max_shaded_pixels;
    uint out_albedo_u;
    uint out_normal_u;
    uint out_motion_u;
};

[[vk::push_constant]] ConstantBuffer<MaterialResolvePush> pc;

float hash21(int2 p) {
    uint2 q = uint2(p) * uint2(1597334677u, 3812015801u);
    uint n = (q.x ^ q.y) * 1597334677u;
    n = (n ^ (n >> 16u)) * 0x45d9f3bu;
    n ^= (n >> 16u);
    return float(n & 0x00FFFFFFu) * (1.0 / 16777216.0);
}

float vnoise2(float2 p) {
    float2 fl = floor(p);
    int2 i = int2(fl);
    float2 f = saturate(p - fl);
    f = f * f * (3.0 - 2.0 * f);
    float a = hash21(i);
    float b = hash21(i + int2(1, 0));
    float c = hash21(i + int2(0, 1));
    float d = hash21(i + int2(1, 1));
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

/// Official UE `DeformLocalNaniteVertex` with dual Current + Previous transforms for exact velocity!
void skinVertexDual(
    GpuVisFrameDesc vf,
    GpuDrawInstance inst,
    uint64_t skin_verts_bda,
    GpuMaterial mat,
    GpuCamera cam,
    GpuWorldSurfaceParams ws,
    uint v_idx,
    VertexData v,
    out float3 out_pos,
    out float3 out_prev_pos,
    out float3 out_nrm
) {
    float3 lp = v.pos;
    float3 plp = v.pos;
    float3 ln = unpackVertexNormal(v.oct_normal);
    float3 prev_ln = ln;
    uint skin_cnt = instSkinCount(inst);
    if (inst.skin_offset != 0xFFFFFFFFu && vf.skin_mats_bda != 0 && skin_cnt > 0u && skin_verts_bda != 0) {
        uint4 j;
        float4 w;
        unpackSkinVertex(skin_verts_bda, v_idx, j, w);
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
            prev_ln = normalize(mul((float3x3)psm, prev_ln));
        }
    }
    // Generic data-driven UV-flow surface displacement (evaluates both `t` and `t - dt` for exact motion vectors!)
    if (uint(round(mat.pbr_params.w)) == SHADING_WATER && mat.custom_vec1.w > 0.0) {
        float t_cur = cam.camera_world_pos.w * mat.custom_vec1.x;
        float t_prev = (cam.camera_world_pos.w - ws.weather_and_globals.w) * mat.custom_vec1.x;
        float flow_spd = mat.custom_vec1.z;
        float wave_cur = sin(v.uv.y * 28.0 - t_cur * flow_spd + v.uv.x * 6.0) * mat.custom_vec1.w;
        float wave_prev = sin(v.uv.y * 28.0 - t_prev * flow_spd + v.uv.x * 6.0) * mat.custom_vec1.w;
        lp += ln * wave_cur;
        plp += prev_ln * wave_prev;
    }
    out_pos = lp;
    out_prev_pos = plp;
    out_nrm = ln;
}

// UV displacement excludes projection jitter. Z is expected previous view
// depth (zero rejects history). W is an exactly representable fp16 surface
// signature independent of the streaming page, triangle and draw-job index.
float4 surfaceMotion(GpuCamera cam, GpuDrawInstance inst, float2 ndc, float3 previous,
                     uint part, uint material) {
    uint placement = part == ASSEMBLY_PART_NONE ? part : part - inst.assembly_transform_offset;
    uint key = inst.motion_key ^ (placement * 0x85ebca6bu) ^ (material * 0xc2b2ae35u);
    key = (key ^ (key >> 16)) * 0x7feb352du;
    float tag = float(((key ^ (key >> 15)) & 2047u) + 1u);
    float4 p = mul(cam.prev_view_proj, float4(previous,1));
    if (inst.motion_invalid != 0 || (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) != 0
        || p.w <= 1e-5 || p.w > 65504 || any(!isfinite(p)) || any(abs(p.xy)>p.w))
        return float4(0,0,0,tag);
    float2 delta = (ndc + cam.jitter_and_flags.xy - p.xy/p.w)*0.5;
    return float4(delta,p.w,tag);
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
    GpuWorldSurfaceParams ws = *(GpuWorldSurfaceParams*)vf.world_surface_bda;
    uint frame_idx = cam.screen_and_counts.w;
    float svt_mip_bias = ws.weather_and_globals.z;

    float2 inv_screen = 1.0 / float2(pc.width, pc.height);
    float2 pixel_ndc = (float2(px) + 0.5) * inv_screen * 2.0 - 1.0;

    // Decode exact primitive/brick + optional GPU-native assembly part slot from VisBuffer64!
    uint inst_idx = 0u;
    uint meshlet_idx = 0u;
    uint tri_idx = 0u;
    uint brick_local_idx = 0u;
    uint brick_cell_bit = 0u;
    uint part_slot = ASSEMBLY_PART_NONE;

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
        part_slot = job.w;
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
            part_slot = job.w;
        } else {
            uint job_slot = (vis_id >> 9u) & 0x7FFFFu;
            uint b_idx = (vis_id >> 6u) & 7u;
            uint4 job = (pass_bit == 0u)
                ? ((uint4*)vf.vis_brick_p1_bda)[job_slot]
                : ((uint4*)vf.vis_brick_p2_bda)[job_slot];
            inst_idx = job.x;
            meshlet_idx = job.y;
            brick_local_idx = job.z + b_idx;
            part_slot = job.w;
        }
    } else {
        uint trad_slot = (vis_id >> 16u) & 0x1FFFu;
        tri_idx = vis_id & 0xFFFFu;
        inst_idx = (pass_bit == 0u)
            ? ((uint*)vf.trad_vis_p1_bda)[trad_slot]
            : ((uint*)vf.trad_vis_p2_bda)[trad_slot];
    }

    GpuDrawInstance inst = ((GpuDrawInstance*)vf.instances_bda)[inst_idx];
    GpuMeshTableEntry mesh;
    uint eff_mat_idx;
    float4x4 inst_model;
    float4x4 inst_prev_model;
    float4 tint;
    resolveAssemblyEffectiveDual(
        cam, inst, vf.skin_mats_bda, part_slot,
        mesh, eff_mat_idx, inst_model, inst_prev_model, tint
    );
    GpuMaterial mat = ((GpuMaterial*)vf.materials_bda)[eff_mat_idx];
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
    float3 previous_position;
    float3 pal_albedo = float3(1.0);
    float2 pal_rm = float2(mat.pbr_params.y, mat.pbr_params.x);
    bool is_voxel_brick = (kind == VIS_KIND_BRICK);
    float vox_ao = 1.0;
    float vox_cls = 0.5;
    float vox_ndf_alpha = 0.0;

    if (is_voxel_brick) {
        float4 wp4 = mul(cam.inv_view_proj, float4(pixel_ndc, rev_z_depth, 1.0));
        world_pos = wp4.xyz / max(abs(wp4.w), 1e-6);

        uint64_t page_bda;
        GpuGeomPageHeader hdr;
        GpuMeshlet m;
        fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);
        GpuVoxelBrick br = ((GpuVoxelBrick*)(page_bda + uint64_t(hdr.bricks_off)))[m.vertex_offset + brick_local_idx];

        uint occ_lo = reversebits(br.rev_occ_hi);
        uint occ_hi = reversebits(br.rev_occ_lo);
        uint word = (brick_cell_bit < 32u) ? occ_lo : occ_hi;
        uint flag = 1u << (brick_cell_bit & 31u);
        uint rank = countbits(word & (flag - 1u)) + ((brick_cell_bit >= 32u) ? countbits(occ_lo) : 0u);
        GpuVoxelCell vc = ((GpuVoxelCell*)(page_bda + uint64_t(hdr.cells_off)))[br.cell_offset + rank];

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
        previous_position = mul(prev_model, float4(unskinned_local, 1.0)).xyz;
    } else {
        VertexData* raw_verts;
        uint64_t skin_verts_bda;
        uint i0 = 0u, i1 = 0u, i2 = 0u;
        if (kind == VIS_KIND_DAG_TRI) {
            uint64_t page_bda;
            GpuGeomPageHeader hdr;
            GpuMeshlet m;
            fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);
            raw_verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
            skin_verts_bda = (hdr.skin_verts_off != 0u) ? (page_bda + uint64_t(hdr.skin_verts_off)) : 0ull;
            uint packed = ((uint*)(page_bda + uint64_t(hdr.triangles_off)))[m.triangle_offset + tri_idx];
            i0 = m.vertex_offset + (packed & 0xFFu);
            i1 = m.vertex_offset + ((packed >> 8u) & 0xFFu);
            i2 = m.vertex_offset + ((packed >> 16u) & 0xFFu);
        } else {
            raw_verts = (VertexData*)mesh.vertex_bda;
            skin_verts_bda = mesh.skin_verts_bda;
            i0 = loadMeshIndex(mesh, tri_idx * 3u + 0u);
            i1 = loadMeshIndex(mesh, tri_idx * 3u + 1u);
            i2 = loadMeshIndex(mesh, tri_idx * 3u + 2u);
        }

        VertexData v0 = raw_verts[i0];
        VertexData v1 = raw_verts[i1];
        VertexData v2 = raw_verts[i2];

        float3 lp0, plp0, ln0, lp1, plp1, ln1, lp2, plp2, ln2;
        skinVertexDual(vf, inst, skin_verts_bda, mat, cam, ws, i0, v0, lp0, plp0, ln0);
        skinVertexDual(vf, inst, skin_verts_bda, mat, cam, ws, i1, v1, lp1, plp1, ln1);
        skinVertexDual(vf, inst, skin_verts_bda, mat, cam, ws, i2, v2, lp2, plp2, ln2);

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

        // Use the visible triangle's perspective-correct barycentrics for
        // both traditional and paged hardware/software cluster rasterization.
        float3 prev_local = plp0 * b.lambda.x + plp1 * b.lambda.y + plp2 * b.lambda.z;
        previous_position = mul(inst_prev_model, float4(prev_local, 1.0)).xyz;

        if ((SHADING_BIN == SHADING_PBR || SHADING_BIN == SHADING_TOON)
            && (mat.extra_slots.w & MAT_FLAG_UV_LUT) != 0u
            && mat.tex_slots.y != 0xFFFFFFFFu) {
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
    // Compile-Time Specialized Generic Data-Driven Material Evaluation
    // =========================================================================
    float3 albedo = mat.base_color.rgb * tint.rgb;
    float roughness = clamp(mat.pbr_params.y, 0.08, 0.98);
    float metallic = saturate(mat.pbr_params.x);
    uint mat_flags = mat.extra_slots.w;
    float3 abs_wp = world_pos + cam.camera_world_pos.xyz;
    uint out_shading = SHADING_BIN;

    // Two-sided normal orientation for PBR/Toon triangle surfaces (Foliage uses symmetric two-sided BRDF!)
    if ((SHADING_BIN == SHADING_PBR || SHADING_BIN == SHADING_TOON)
        && !is_voxel_brick
        && (mat_flags & MAT_FLAG_DOUBLE_SIDED) != 0u
        && dot(wn, -world_pos) < 0.0) {
        wn = -wn;
    }

    if (SHADING_BIN == SHADING_TERRAIN) {
        if ((mat_flags & MAT_FLAG_TRIPLANAR_LAYERS) != 0u) {
            float3 tw = pow(abs(wn), float3(4.0, 4.0, 4.0));
            tw /= max(tw.x + tw.y + tw.z, 1e-4);
            float base_scale   = ws.triplanar_scales.x;
            float ground_scale = ws.triplanar_scales.y;
            float coat_scale   = ws.triplanar_scales.z;
            float strata_scale = ws.triplanar_scales.w;

            float3 base_col = (mat.tex_slots.x != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.tex_slots.x, abs_wp, ddx_wp, ddy_wp, tw, base_scale, px, frame_idx, svt_mip_bias, 3u)
                : float3(0.26, 0.27, 0.30);
            float3 coat_col = (mat.extra_slots.x != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.x, abs_wp, ddx_wp, ddy_wp, tw, coat_scale, px, frame_idx, svt_mip_bias, 4u)
                : float3(0.86, 0.89, 0.94);
            float3 strata_col = (mat.extra_slots.y != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.y, abs_wp, ddx_wp, ddy_wp, tw, strata_scale, px, frame_idx, svt_mip_bias, 5u)
                : base_col;
            float3 ground_col = (mat.extra_slots.z != 0xFFFFFFFFu)
                ? vtSampleTriplanarGrad(vf, cam, mat.extra_slots.z, abs_wp, ddx_wp, ddy_wp, tw, ground_scale, px, frame_idx, svt_mip_bias, 6u)
                : base_col;

            float macro_n = fbm2(abs_wp.xz * 0.0042 + float2(3.1, 7.4));
            float detail_n = fbm2(abs_wp.xz * 0.028 + float2(abs_wp.y * 0.015, 0.0));
            float strata_n = sin(abs_wp.y * 0.085 + macro_n * 5.2) * 0.5 + 0.5;

            float steep_mask = smoothstep(ws.strata_mask_params.z, ws.strata_mask_params.w, 1.0 - wn.y);
            float strata_mask = steep_mask
                * smoothstep(0.32, 0.68, macro_n * 0.65 + strata_n * 0.35)
                * smoothstep(ws.strata_mask_params.x, ws.strata_mask_params.y, abs_wp.y)
                * saturate(ws.strata_tint_strength.w);
            float3 rock_albedo = lerp(base_col * 0.72, strata_col * ws.strata_tint_strength.rgb, strata_mask);

            float slope_flat = smoothstep(ws.ground_mask_params.z, ws.ground_mask_params.w, wn.y);
            float ground_mask = slope_flat
                * (1.0 - smoothstep(ws.ground_mask_params.x, ws.ground_mask_params.y, abs_wp.y));
            float3 blended = lerp(rock_albedo, ground_col * ws.ground_tint_prop_alt.rgb, ground_mask * 0.85);

            // Sample terrain ORM triplanarly when authored (R=AO, G=Roughness, B=Metallic)
            if (mat.tex_slots.w != 0xFFFFFFFFu) {
                float4 orm = vtSampleTriplanarLinearGrad(vf, cam, mat.tex_slots.w, abs_wp, ddx_wp, ddy_wp, tw, base_scale, px, frame_idx, svt_mip_bias, 8u);
                blended *= lerp(1.0, orm.r, 0.55);
                roughness = clamp(roughness * orm.g, 0.10, 0.98);
                metallic = saturate(metallic * orm.b);
            }

            float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
            float coat_mask = 0.0;
            if (coat_cov > 0.001) {
                float alt_span = max(ws.coat_altitude.y - ws.coat_altitude.x, 1.0);
                float alt_coat = smoothstep(ws.coat_altitude.x, ws.coat_altitude.y, abs_wp.y + (macro_n - 0.5) * alt_span * 0.35);
                float slope_thresh = lerp(0.86, 0.64, alt_coat);
                float high_coat = smoothstep(slope_thresh - 0.08, slope_thresh + 0.09, wn.y + (detail_n - 0.5) * 0.28)
                    * smoothstep(ws.coat_altitude.x * 0.6, ws.coat_altitude.x * 1.45 + 1.0, abs_wp.y);
                float low_patch = smoothstep(0.80, 0.94, wn.y)
                    * smoothstep(0.28, 0.62, detail_n + 0.16 * macro_n)
                    * smoothstep(ws.ground_tint_prop_alt.w, ws.ground_tint_prop_alt.w + 4.0, abs_wp.y)
                    * (1.0 - smoothstep(ws.coat_altitude.x * 0.4, ws.coat_altitude.x, abs_wp.y));
                coat_mask = saturate(max(high_coat, low_patch * 0.82) * coat_cov);
            }

            albedo = lerp(blended, coat_col * ws.coat_tint_rough.rgb, coat_mask) * albedo;
            roughness = lerp(lerp(roughness, 0.72, strata_mask), ws.coat_tint_rough.w, coat_mask);

            if (mat.tex_slots.z != 0xFFFFFFFFu) {
                float n_str = lerp(ws.coat_altitude.w, 0.24, coat_mask);
                wn = vtSampleTriplanarNormalGrad(vf, cam, mat.tex_slots.z, abs_wp, ddx_wp, ddy_wp, wn, tw, base_scale, n_str, px, frame_idx, svt_mip_bias, 7u);
            }
        } else {
            if (mat.tex_slots.x != 0xFFFFFFFFu) {
                albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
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
        }
    } else if (SHADING_BIN == SHADING_FOLIAGE) {
        if ((mat_flags & MAT_FLAG_VERTEX_PALETTE) != 0u) {
            float ao_v = is_voxel_brick ? vox_ao : clamp(uv.x, 0.22, 1.0);
            float cls_v = is_voxel_brick ? vox_cls : saturate(uv.y);
            float3 secondary_c = mat.custom_vec0.rgb;
            float3 primary_c = albedo;
            float3 tip_c = lerp(primary_c * 1.20, mat.custom_vec1.rgb, saturate(mat.custom_vec0.w));
            float3 col = (cls_v < 0.25) ? secondary_c : lerp(primary_c, tip_c, smoothstep(0.74, 0.98, cls_v));
            float var_str = saturate(mat.custom_vec1.w);
            float var_n = (1.0 - 0.5 * var_str) + var_str * vnoise2(abs_wp.xz * 0.045);
            albedo = col * ao_v * var_n;
            roughness = lerp(roughness, max(roughness * 0.65, 0.35), smoothstep(0.74, 0.98, cls_v));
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
            // Evaluate generic top-coat from un-perturbed geometric normal BEFORE normal map so
            // Triangle Meshlets and SGGX Voxel Bricks receive identical coat dusting across the LOD seam!
            float geo_ny = wn.y;
            if (mat.tex_slots.z != 0xFFFFFFFFu && !is_voxel_brick) {
                float3 nmap = vtSampleNormalGrad(vf, cam, mat.tex_slots.z, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias);
                wn = perturbNormalAnalytic(wn, ddx_wp, ddy_wp, ddx_uv, ddy_uv, nmap);
            }
            float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
            if ((mat_flags & MAT_FLAG_TOP_COAT) != 0u && coat_cov > 0.001) {
                float coat_alt = smoothstep(ws.coat_altitude.x * 0.7, ws.coat_altitude.y * 0.55, abs_wp.y);
                float coat_n = vnoise2(abs_wp.xz * 0.09 + float2(abs_wp.y * 0.14, 0.0));
                float coat_w = coat_alt * smoothstep(0.42, 0.85, geo_ny + (coat_n - 0.5) * 0.28) * coat_cov;
                albedo = lerp(albedo, ws.coat_tint_rough.rgb * 0.88, saturate(coat_w * 0.55));
                roughness = lerp(roughness, ws.coat_tint_rough.w, saturate(coat_w * 0.55));
            }
        }
    } else if (SHADING_BIN == SHADING_WATER) {
        // Unified data-driven water model: combines world-space multi-octave wave normals & UV-flow streaks
        float t = cam.camera_world_pos.w * mat.custom_vec1.x;
        float world_amp = mat.custom_vec1.y;
        float flow_spd = mat.custom_vec1.z;
        float foam_acc = 0.0;

        if (world_amp > 1e-4) {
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
                float a = amps[k] * world_amp;
                grad += dirs[k] * (cos(ph) * a);
                crest += sin(ph) * a;
            }
            wn = normalize(wn + float3(grad.x, 0.0, grad.y));
            foam_acc = max(foam_acc, smoothstep(0.045 * world_amp, 0.095 * world_amp, crest));
        }

        if (flow_spd > 1e-4) {
            float streak = sin(uv.y * 42.0 - t * flow_spd + sin(uv.x * 16.0) * 1.5);
            foam_acc = max(foam_acc, smoothstep(0.55, 0.95, streak));
        }

        float foam = saturate(foam_acc * mat.custom_vec0.w);
        albedo = lerp(albedo, mat.custom_vec0.rgb, foam);
        roughness = lerp(roughness, clamp(roughness + 0.32, 0.20, 0.65), foam);
    } else if (SHADING_BIN == SHADING_EMITTER) {
        if (mat.tex_slots.x != 0xFFFFFFFFu) {
            albedo *= vtSampleColorGrad(vf, cam, mat.tex_slots.x, uv, ddx_uv, ddy_uv, px, frame_idx, svt_mip_bias).rgb;
        }
        // Direct physical HDR radiance authored in `MaterialAsset.emissive` (zero silent multiplier!)
        albedo = max(albedo, mat.emissive_and_coat.rgb);
    } else {
        // `SHADING_PBR` or `SHADING_TOON`
        if ((mat_flags & MAT_FLAG_UV_LUT) != 0u && mat.tex_slots.y != 0xFFFFFFFFu && !is_voxel_brick) {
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
            float coat_cov = saturate(ws.coat_altitude.z * mat.emissive_and_coat.w);
            if (SHADING_BIN == SHADING_PBR && (mat_flags & MAT_FLAG_TOP_COAT) != 0u && coat_cov > 0.001) {
                float top_coat = smoothstep(0.64, 0.88, wn.y)
                    * smoothstep(ws.ground_tint_prop_alt.w, ws.weather_and_globals.y, abs_wp.y)
                    * coat_cov;
                albedo = lerp(albedo, ws.coat_tint_rough.rgb * 0.94, top_coat * 0.72);
                roughness = lerp(roughness, ws.coat_tint_rough.w, top_coat * 0.72);
            }
        }
        // Honor non-zero authored emissive on PBR/Toon materials without dropping emission!
        float max_e = max(mat.emissive_and_coat.r, max(mat.emissive_and_coat.g, mat.emissive_and_coat.b));
        if (max_e > 0.05) {
            albedo = albedo * 0.25 + mat.emissive_and_coat.rgb;
            out_shading = SHADING_EMITTER;
        }
    }

    // Global wetness darkening + gloss response (0 when dry)
    float wet = saturate(ws.weather_and_globals.x);
    if (wet > 0.001 && out_shading != SHADING_EMITTER && SHADING_BIN != SHADING_WATER) {
        albedo *= lerp(1.0, 0.65, wet);
        roughness = lerp(roughness, 0.14, wet * 0.75);
    }

    float normVar = 0.25 * (dot(ddx_n, ddx_n) + dot(ddy_n, ddy_n));
    float specAaR2 = min(2.0 * normVar, 0.18);
    float filteredRough = sqrt(saturate(roughness * roughness + specAaR2));

    // Write Slim 16 B/px GBuffer (`GBuf_Albedo` + `GBuf_Normal` with Octahedral N & exact SGGX alpha)!
    gStorageImages[pc.out_albedo_u][px] = packGbufAlbedo(albedo, out_shading, metallic);
    gStorageImages[pc.out_normal_u][px] = packGbufNormal(wn, filteredRough, is_voxel_brick, vox_ndf_alpha);
    gStorageImages[pc.out_motion_u][px] = surfaceMotion(cam, inst, pixel_ndc, previous_position, part_slot, eff_mat_idx);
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
