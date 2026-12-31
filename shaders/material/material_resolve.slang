// Vis64 interpolation and motion for indexed triangles, cluster meshlets and voxels.
// Material model specialization and secondary ray evaluation share material_eval.slang.
import core.common;
import core.skinning;
import core.virtual_texture;
import geometry.tessellation;
#include "material/material_eval.slang"

struct MaterialResolvePush {
    uint64_t vis_frame_bda;
    uint width;
    uint height;
    uint max_shaded_pixels;
    uint out_albedo_u;
    uint out_normal_u;
    uint out_motion_u;
    float2 gradientScale;
};

[[vk::push_constant]] ConstantBuffer<MaterialResolvePush> pc;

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
void skinVertexDual<let BIN : uint>(
    GpuVisFrameDesc vf,
    GpuDrawInstance inst,
    uint64_t skin_verts_bda,
    GpuMaterial mat,
    GpuCamera cam,
    float4x4 inst_model,
    float dt_s,
    uint v_idx,
    VertexData v,
    bool is_dag_tri,
    bool skip_rvt_vert_disp,
    out float3 out_pos,
    out float3 out_prev_pos,
    out float3 out_nrm
) {
    float3 lp = v.pos;
    float3 plp = v.pos;
    float3 ln = unpackVertexNormal(v.oct_normal);
    float3 prev_ln = ln;
    uint4 j;
    float4 w;
    if (loadSkinWeights(inst, vf.skin_mats_bda, skin_verts_bda, v_idx, j, w)) {
        float4x4 sm = blendedSkinMatrix(vf.skin_mats_bda, inst.skin_offset, j, w);
        lp = mul(sm, float4(v.pos, 1.0)).xyz;
        ln = normalize(mul((float3x3)sm, ln));
        uint prev_off = previousSkinOffset(inst);
        if (prev_off != inst.skin_offset) {
            float4x4 psm = blendedSkinMatrix(vf.skin_mats_bda, prev_off, j, w);
            plp = mul(psm, float4(v.pos, 1.0)).xyz;
            prev_ln = normalize(mul((float3x3)psm, prev_ln));
        } else {
            plp = lp;
            prev_ln = ln;
        }
    }
    // Generic data-driven UV-flow surface displacement (indexed water meshes only; matches `geometry_vis.slang`).
    if (BIN == SHADING_WATER && !is_dag_tri && mat.custom_vec1.w > 0.0) {
        float t_cur = cam.camera_world_pos.w * mat.custom_vec1.x;
        float t_prev = (cam.camera_world_pos.w - dt_s) * mat.custom_vec1.x;
        float flow_spd = mat.custom_vec1.z;
        float wave_cur = sin(v.uv.y * 28.0 - t_cur * flow_spd + v.uv.x * 6.0) * mat.custom_vec1.w;
        float wave_prev = sin(v.uv.y * 28.0 - t_prev * flow_spd + v.uv.x * 6.0) * mat.custom_vec1.w;
        lp += ln * wave_cur;
        plp += prev_ln * wave_prev;
    }
    // Systematic RVT Height/Displacement vertex offset (traditional indexed meshes only;
    // Nanite-tessellated NDAG meshes keep base vertices undisplaced for UE6's 2-iteration inverse solver!).
    uint mflags = mat.extra_slots.w;
    if (BIN != SHADING_PBR && !is_dag_tri && !skip_rvt_vert_disp
        && (mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
            == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_RVT_WRITER))
    {
        float3 abs_wp = mul(inst_model, float4(lp, 1.0)).xyz + cam.camera_world_pos.xyz;
        float dh = rvtSampleDisplacementDelta(cam, abs_wp.xz);
        float inv_s = rcp(max(maxAxisScale(inst_model), 1e-4));
        lp += ln * (dh * inv_s);
        plp += prev_ln * (dh * inv_s);
    } else if (BIN != SHADING_PBR && !skip_rvt_vert_disp
               && (mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE | MAT_FLAG_RVT_WRITER))
                   == (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE)
               && v.uv.y > 0.05)
    {
        float3 abs_wp = mul(inst_model, float4(lp, 1.0)).xyz + cam.camera_world_pos.xyz;
        float2 push_xz;
        float trample = rvtSampleFoliageTrample(cam, abs_wp.xz, push_xz);
        if (trample > 0.01) {
            float bend = trample * v.uv.y;
            float3 push_local = mul(invert3x3((float3x3)inst_model), float3(push_xz.x, 0.0, push_xz.y));
            lp.y *= (1.0 - 0.72 * bend);
            lp += push_local * (0.28 * bend);
            plp.y *= (1.0 - 0.72 * bend);
            plp += push_local * (0.28 * bend);
        }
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
    uint placement = part == ASSEMBLY_PART_NONE ? part : part - instAssemblyOffset(inst);
    uint key = inst.motion_key ^ (placement * 0x85ebca6bu) ^ (material * 0xc2b2ae35u);
    key = (key ^ (key >> 16)) * 0x7feb352du;
    float tag = float(((key ^ (key >> 15)) & 2047u) + 1u);
    float4 p = mul(cam.prev_view_proj, float4(previous,1));
    if (instMotionInvalid(inst) || (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) != 0
        || p.w <= 1e-5 || p.w > 65504 || any(!isfinite(p)) || any(abs(p.xy)>p.w))
        return float4(0,0,0,tag);
    float2 delta = (ndc + cam.jitter_and_flags.xy - p.xy/p.w)*0.5;
    return float4(delta,p.w,tag);
}

struct ResolvedGeometry {
    float3 wn;
    float2 uv;
    float2 ddx_uv;
    float2 ddy_uv;
    float3 ddx_wp;
    float3 ddy_wp;
    float3 ddx_n;
    float3 ddy_n;
    float3 previous_position;
    float3 pal_albedo;
    float2 pal_rm;
    float  vox_ao;
    float  vox_cls;
    float  vox_ndf_alpha;
    GpuVoxelCell cell;
};

void resolveVoxelBrick(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    GpuDrawInstance inst,
    float4x4 inst_model,
    float4x4 inst_prev_model,
    uint meshlet_idx,
    uint brick_local_idx,
    uint brick_cell_bit,
    uint part_slot,
    float3 world_pos,
    inout ResolvedGeometry g
) {
    uint64_t page_bda;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;
    fetchPagedCluster(cam, meshlet_idx, page_bda, hdr, m);
    GpuVoxelBrick br = ((GpuVoxelBrick*)(page_bda + uint64_t(hdr.bricks_off)))[meshletVertexOffset(m) + brick_local_idx];

    uint occ_lo = reversebits(br.rev_occ_hi);
    uint occ_hi = reversebits(br.rev_occ_lo);
    uint word = (brick_cell_bit < 32u) ? occ_lo : occ_hi;
    uint flag = 1u << (brick_cell_bit & 31u);
    uint rank = countbits(word & (flag - 1u)) + ((brick_cell_bit >= 32u) ? countbits(occ_lo) : 0u);
    GpuVoxelCell vc = ((GpuVoxelCell*)(page_bda + uint64_t(hdr.cells_off)))[br.cell_offset + rank];

    uint br_joint = brickJointIdx(br);
    float4x4 curr_model = (part_slot == ASSEMBLY_PART_NONE)
        ? brickModel(inst, vf.skin_mats_bda, inst.skin_offset, br_joint, inst_model)
        : inst_model;
    float4x4 prev_model = (part_slot == ASSEMBLY_PART_NONE)
        ? brickModel(inst, vf.skin_mats_bda, previousSkinOffset(inst), br_joint, inst_prev_model)
        : inst_prev_model;

    float3 local_n;
    unpackNormalAndSggx(vc.packed_normal, local_n, g.vox_ndf_alpha);
    // Preserve world-space SGGX symmetry axis without view-flipping `wn.y` upside-down
    // (keeps altitude frost dusting & SkyLight SH irradiance seamless with Triangle meshlets!).
    float3x3 world_to_local = invert3x3((float3x3)curr_model);
    float3 transformed_n = mul(local_n, world_to_local);
    g.wn = dot(transformed_n, transformed_n) > 0.0 ? normalize(transformed_n) : local_n;
    g.cell = vc;
    g.vox_ao = clamp(float(vc.properties & 255u) / 255.0, 0.22, 1.0);
    g.vox_cls = float((vc.properties >> 8) & 255u) / 255.0;
    g.uv = unpackVoxelUv(vc.exposed_mask);

    float inst_scale = maxAxisScale(curr_model);
    float dist = max(length(world_pos), 1.0);
    float px_per_cell = (br.origin_size.w * inst_scale * 0.5 * float(pc.height) * abs(cam.proj[1][1])) / dist;
    // Match voxel texture mip gradient closely to Triangle meshlet `ddx_uv` across the LOD seam,
    // and reconstruct approximate world-space screen derivatives so triplanar/RVT bricks pick proper mips!
    float g_step = clamp(0.014 / max(px_per_cell, 0.35), 0.0015, 0.035);
    g.ddx_uv = float2(g_step, 0.0);
    g.ddy_uv = float2(0.0, g_step);
    float world_per_px = dist / max(0.5 * float(pc.height) * abs(cam.proj[1][1]), 1.0);
    float3x3 tb = buildTangentBasis(g.wn);
    g.ddx_wp = tb[0] * world_per_px;
    g.ddy_wp = tb[1] * world_per_px;

    bool static_brick = !instHasPrevModel(inst) && inst.skin_offset == 0xffffffffu && part_slot == ASSEMBLY_PART_NONE;
    if (static_brick) {
        g.previous_position = world_pos;
    } else {
        float3 c_trans = float3(curr_model[0][3], curr_model[1][3], curr_model[2][3]);
        float3 unskinned_local = mul(world_to_local, world_pos - c_trans);
        g.previous_position = mul(prev_model, float4(unskinned_local, 1.0)).xyz;
    }
}

void resolveTriangleSurface<let BIN : uint>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    GpuDrawInstance inst,
    GpuMaterial mat,
    float4x4 inst_model,
    float4x4 inst_prev_model,
    uint kind,
    uint meshlet_idx,
    uint tri_idx,
    uint part_slot,
    uint2 px,
    float2 pixel_ndc,
    float2 inv_screen,
    float4 hit,
    float3 world_pos,
    inout ResolvedGeometry g
) {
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
        uint packed = ((uint*)(page_bda + uint64_t(hdr.triangles_off)))[meshletTriangleOffset(m) + tri_idx];
        uint m_voff = meshletVertexOffset(m);
        i0 = m_voff + (packed & 0xFFu);
        i1 = m_voff + ((packed >> 8u) & 0xFFu);
        i2 = m_voff + ((packed >> 16u) & 0xFFu);
    } else {
        // Traditional hits carry no assembly part. DAG pages own their vertex streams.
        GpuMeshTableEntry mesh = instMesh(inst, cam);
        raw_verts = (VertexData*)mesh.vertex_bda;
        skin_verts_bda = mesh.skin_verts_bda;
        i0 = loadMeshIndex(mesh, tri_idx * 3u + 0u);
        i1 = loadMeshIndex(mesh, tri_idx * 3u + 1u);
        i2 = loadMeshIndex(mesh, tri_idx * 3u + 2u);
    }

    VertexData v0 = raw_verts[i0];
    VertexData v1 = raw_verts[i1];
    VertexData v2 = raw_verts[i2];

    bool is_dag_tri = (kind == VIS_KIND_DAG_TRI);
    bool is_tess_dag = (BIN != SHADING_PBR) && is_dag_tri && materialWantsTessellation(mat);
    float dt_s = (BIN == SHADING_WATER && vf.world_surface_bda != 0)
        ? ((GpuWorldSurfaceParams*)vf.world_surface_bda)->weather_and_globals.w
        : 0.0;

    float3 lp0, plp0, ln0, lp1, plp1, ln1, lp2, plp2, ln2;
    skinVertexDual<BIN>(vf, inst, skin_verts_bda, mat, cam, inst_model, dt_s, i0, v0, is_dag_tri, is_tess_dag, lp0, plp0, ln0);
    skinVertexDual<BIN>(vf, inst, skin_verts_bda, mat, cam, inst_model, dt_s, i1, v1, is_dag_tri, is_tess_dag, lp1, plp1, ln1);
    skinVertexDual<BIN>(vf, inst, skin_verts_bda, mat, cam, inst_model, dt_s, i2, v2, is_dag_tri, is_tess_dag, lp2, plp2, ln2);

    float3 wp0 = mul(inst_model, float4(lp0, 1.0)).xyz;
    float3 wp1 = mul(inst_model, float4(lp1, 1.0)).xyz;
    float3 wp2 = mul(inst_model, float4(lp2, 1.0)).xyz;
    // The static HLOD baker transforms each authored normal by M^-T.
    // Both indexed and DAG triangles must agree before interpolation.
    float3x3 normal_matrix = normalMatrix((float3x3)inst_model);
    float3 wn0 = normalize(mul(normal_matrix, ln0));
    float3 wn1 = normalize(mul(normal_matrix, ln1));
    float3 wn2 = normalize(mul(normal_matrix, ln2));

    AnalyticBary b;
    float3 tess_local_hit = float3(0.0);
    if (is_tess_dag) {
        // Exact UE6 `NaniteVertexFactory.ush:1084-1112` + `Barycentrics.ush:126-186`!
        // Reconstruct displaced 3D surface point in object-local space and run 2-iteration
        // normal-projection inverse solver -> zero extra bits in `VisBuffer64`!
        float3x3 inv_m = invert3x3((float3x3)inst_model);
        float3 t_rel = float3(inst_model[0][3], inst_model[1][3], inst_model[2][3]);
        float3 cam_local = mul(inv_m, -t_rel);
        tess_local_hit = mul(inv_m, world_pos - t_rel);

        // `hit_x` and `hit_y` differ from `hit` only by one NDC column step (2 FMA adds vs 2 4x4 matmuls!).
        float4 ivp_col0 = float4(cam.inv_view_proj[0][0], cam.inv_view_proj[1][0], cam.inv_view_proj[2][0], cam.inv_view_proj[3][0]);
        float4 ivp_col1 = float4(cam.inv_view_proj[0][1], cam.inv_view_proj[1][1], cam.inv_view_proj[2][1], cam.inv_view_proj[3][1]);
        float4 hit_x = hit + ivp_col0 * (2.0 * inv_screen.x);
        float4 hit_y = hit + ivp_col1 * (2.0 * inv_screen.y);
        float3 pos_local_x = mul(inv_m, hit_x.xyz / max(abs(hit_x.w), 1e-6) - t_rel);
        float3 pos_local_y = mul(inv_m, hit_y.xyz / max(abs(hit_y.w), 1e-6) - t_rel);

        DisplacedBary db = computeDisplacedBary(
            cam_local, tess_local_hit, pos_local_x, pos_local_y,
            lp0, lp1, lp2, ln0, ln1, ln2
        );
        b.lambda = db.lambda;
        b.ddx = db.ddx;
        b.ddy = db.ddy;
    } else {
        float4 c0 = mul(cam.view_proj, float4(wp0, 1.0));
        float4 c1 = mul(cam.view_proj, float4(wp1, 1.0));
        float4 c2 = mul(cam.view_proj, float4(wp2, 1.0));
        b = computeAnalyticBary(c0, c1, c2, pixel_ndc, inv_screen);
    }

    g.wn = normalize(wn0 * b.lambda.x + wn1 * b.lambda.y + wn2 * b.lambda.z + float3(0.0, 1e-5, 0.0));
    g.uv = v0.uv * b.lambda.x + v1.uv * b.lambda.y + v2.uv * b.lambda.z;

    g.ddx_uv = clamp(v0.uv * b.ddx.x + v1.uv * b.ddx.y + v2.uv * b.ddx.z, float2(-0.5), float2(0.5));
    g.ddy_uv = clamp(v0.uv * b.ddy.x + v1.uv * b.ddy.y + v2.uv * b.ddy.z, float2(-0.5), float2(0.5));
    g.ddx_wp = wp0 * b.ddx.x + wp1 * b.ddx.y + wp2 * b.ddx.z;
    g.ddy_wp = wp0 * b.ddy.x + wp1 * b.ddy.y + wp2 * b.ddy.z;
    g.ddx_n  = wn0 * b.ddx.x + wn1 * b.ddx.y + wn2 * b.ddx.z;
    g.ddy_n  = wn0 * b.ddy.x + wn1 * b.ddy.y + wn2 * b.ddy.z;

    if (is_tess_dag && (mat.extra_slots.w & MAT_FLAG_TESSELLATE_HEIGHT_MAP) != 0u) {
        float inst_scale = maxAxisScale(inst_model);
        g.wn = perturbDisplacedHeightNormal(
            cam, vf, mat, tess_local_hit, g.wn, (float3x3)inst_model,
            g.ddx_wp, g.ddy_wp, g.uv, g.ddx_uv, g.ddy_uv, px, inst_scale
        );
    }

    // Static world geometry (`!prev_model && !skinned && !assembly && !animated_water`)
    // has zero local displacement -> `previous_position == world_pos` directly (skips 2 mat4 muls!).
    bool is_static_tri = !instHasPrevModel(inst)
        && inst.skin_offset == 0xffffffffu
        && part_slot == ASSEMBLY_PART_NONE
        && !(BIN == SHADING_WATER && !is_dag_tri && mat.custom_vec1.w > 0.0);
    if (is_static_tri) {
        g.previous_position = world_pos;
    } else {
        float3 cur_local = lp0 * b.lambda.x + lp1 * b.lambda.y + lp2 * b.lambda.z;
        float3 prev_local = plp0 * b.lambda.x + plp1 * b.lambda.y + plp2 * b.lambda.z;
        if (is_tess_dag) {
            float3 skin_delta = prev_local - cur_local;
            g.previous_position = mul(inst_prev_model, float4(tess_local_hit + skin_delta, 1.0)).xyz;
        } else {
            float3 displacement = mul(inst_prev_model, float4(prev_local, 1.0)).xyz
                                - mul(inst_model, float4(cur_local, 1.0)).xyz;
            g.previous_position = world_pos + displacement;
        }
    }

    if ((BIN == MATERIAL_PBR_EXTENDED || BIN == SHADING_TOON)
        && (mat.extra_slots.w & MAT_FLAG_UV_LUT) != 0u
        && mat.tex_slots.y != 0xFFFFFFFFu) {
        float3 pa0, pa1, pa2;
        float2 pr0, pr1, pr2;
        vtLoadPalette(vf.vt_table_bda, mat.tex_slots.y, int(round(v0.uv.x)), pa0, pr0);
        vtLoadPalette(vf.vt_table_bda, mat.tex_slots.y, int(round(v1.uv.x)), pa1, pr1);
        vtLoadPalette(vf.vt_table_bda, mat.tex_slots.y, int(round(v2.uv.x)), pa2, pr2);
        g.pal_albedo = pa0 * b.lambda.x + pa1 * b.lambda.y + pa2 * b.lambda.z;
        g.pal_rm     = pr0 * b.lambda.x + pr1 * b.lambda.y + pr2 * b.lambda.z;
    }
}

// Compile the common PBR dispatch without the graph interpreter or
// extended material payload. The deferred model remains SHADING_PBR.
void resolveMaterial<let BIN : uint>(uint3 groupID, uint3 gtid) {
    uint SHADING_BIN=BIN==MATERIAL_PBR_EXTENDED ? SHADING_PBR : BIN;
    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;
    GpuShadingBinMeta meta = ((GpuShadingBinMeta*)vf.mat_bin_meta_bda)[BIN];
    uint elem_idx = (groupID.y * meta.groups_per_row + groupID.x) * 64u + gtid.x;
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

    GpuCamera cam = *(GpuCamera*)vf.camera_bda;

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
        tri_idx = vis_id & 0x7Fu;
        uint4 job = loadVisTriangle(vf, vis_id);
        inst_idx = job.x;
        meshlet_idx = job.y;
        part_slot = job.w;
    } else if (kind == VIS_KIND_BRICK) {
        brick_cell_bit = vis_id & 63u;
        uint4 job = loadVisBrick(vf, vis_id);
        inst_idx = job.x;
        meshlet_idx = job.y;
        brick_local_idx = job.z;
        part_slot = job.w;
    } else {
        decodeTradTri(vf, vis_id, inst_idx, tri_idx);
    }

    GpuDrawInstance inst = ((GpuDrawInstance*)vf.instances_bda)[inst_idx];
    uint eff_mat_idx;
    float4x4 inst_model;
    float4x4 inst_prev_model;
    float4 tint;
    resolveAssemblyEffectiveDual(
        cam, inst, vf.skin_mats_bda, part_slot,
        eff_mat_idx, inst_model, inst_prev_model, tint
    );
    GpuMaterial mat = ((GpuMaterial*)vf.materials_bda)[eff_mat_idx];

    // Anchor motion at the winning sample. At a grazing angle the projected
    // determinant of a long, narrow triangle can lose several bits. A second
    // reconstruction from its barycentrics would turn that error into velocity
    // even when the object and camera were both completely stationary.
    float4 hit = mul(cam.inv_view_proj, float4(pixel_ndc, rev_z_depth, 1.0));
    float3 world_pos = hit.xyz / max(abs(hit.w), 1e-6);

    ResolvedGeometry g = (ResolvedGeometry)0;
    g.wn = float3(0.0, 1.0, 0.0);
    g.pal_albedo = float3(1.0);
    g.pal_rm = float2(mat.pbr_params.y, mat.pbr_params.x);
    g.vox_ao = 1.0;
    g.vox_cls = 0.5;
    bool is_voxel_brick = (kind == VIS_KIND_BRICK);

    if (is_voxel_brick) {
        resolveVoxelBrick(
            cam, vf, inst, inst_model, inst_prev_model,
            meshlet_idx, brick_local_idx, brick_cell_bit, part_slot, world_pos, g
        );
    } else {
        resolveTriangleSurface<BIN>(
            cam, vf, inst, mat, inst_model, inst_prev_model,
            kind, meshlet_idx, tri_idx, part_slot, px, pixel_ndc, inv_screen, hit, world_pos, g
        );
    }

    SurfaceData s = baseSurface(mat, eff_mat_idx, tint);
    s.p = world_pos;
    s.n = g.wn;
    s.uv = g.uv;
    uint tag = uint(mat.displacement.z) | (uint(mat.displacement.w) << 16);
    bool palette = (mat.extra_slots.w & MAT_FLAG_VERTEX_PALETTE) != 0;
    bool tinted = any(abs(tint - 1) > 0.0001);
    // A graph may transform its tint nonlinearly, and a palette tints
    // only the primary color. Edits and variants always have a live path.
    bool baked = is_voxel_brick && tag != 0 && g.cell.material == tag &&
        !(tinted && (mat.program != 0 || palette || (mat.extra_slots.w & MAT_FLAG_BASE_SCALE) != 0));
    float normalSlope = 0;
    if (baked) {
        float3 rgb = float3(uint3(g.cell.color_rough, g.cell.color_rough >> 8, g.cell.color_rough >> 16) & 255u) / 255.0;
        s.base = rgb * rgb * tint.rgb;
        s.rough = float(g.cell.color_rough >> 24) / 255.0;
        s.metal = float((g.cell.properties >> 16) & 255u) / 255.0;
        s.emission = unpackRadiance(g.cell.emission);
        normalSlope = float(g.cell.properties >> 24) / 255.0;
        if (palette && SHADING_BIN == SHADING_FOLIAGE) {
            float v = saturate(mat.custom_vec1.w);
            s.base *= 1.0 + v * (vnoise2((world_pos + cam.camera_world_pos.xyz).xz * 0.045) - 0.5);
        }
        finishSurface(s, saturate(((GpuWorldSurfaceParams*)vf.world_surface_bda)->weather_and_globals.x));
        if (s.anisotropy != 0) s.tangent = uvTangent(s.n, g.ddx_wp, g.ddy_wp, g.ddx_uv, g.ddy_uv);
    } else {
        // Adjust only texture derivatives. Preserve the true coverage,
        // geometric normal variance and independent secondary-ray cones.
        float2 scale = pc.gradientScale;
        evaluateSurface<BIN>(
            cam, vf, mat, SHADING_BIN, -world_pos,
            g.ddx_wp * scale.x, g.ddy_wp * scale.y, g.ddx_uv * scale.x, g.ddy_uv * scale.y,
            px, is_voxel_brick, g.vox_ao, g.vox_cls, g.pal_albedo, g.pal_rm, s
        );
    }
    uint encoded = eff_mat_idx;
    if ((BIN == MATERIAL_PBR_EXTENDED || BIN == SHADING_EMITTER) && (mat.extra_slots.w & MAT_FLAG_COVERAGE_PAIR) != 0) {
        float z = abs(mul(cam.view, float4(world_pos, 1)).z);
        float footprint = 2.0 * z / max(abs(cam.proj[1][1]) * float(pc.height), 1e-5);
        float le = filterCoverage(mat, invert3x3((float3x3)inst_model), -world_pos, footprint, s);
        encoded |= uint(round(saturate(le) * 65535.0)) << 10;
    } else if (s.anisotropy != 0) {
        uint2 oct = uint2(round(saturate(octEncode(s.tangent) * 0.5 + 0.5) * 2047.0));
        encoded |= (oct.x << 10) | (oct.y << 21);
    }
    float3 albedo = s.shading == SHADING_EMITTER ? s.emission : s.base;
    float roughness = s.rough;
    ((uint*)cam.surface_bda)[px.y * pc.width + px.x] = encoded;
    float normVar = 0.25 * (dot(g.ddx_n, g.ddx_n) + dot(g.ddy_n, g.ddy_n));
    // Foliage lighting already convolves the SGGX normal distribution.
    // Other bins need its variance once when reducing to a single normal.
    float geoSlope = (is_voxel_brick && SHADING_BIN != SHADING_FOLIAGE) ? g.vox_ndf_alpha * g.vox_ndf_alpha : 0.0;
    float specAaR2 = min(2.0 * normVar + normalSlope + geoSlope, 0.18);
    float filteredRough = sqrt(saturate(roughness * roughness + specAaR2));

    // Write Slim 16 B/px GBuffer (`GBuf_Albedo` + `GBuf_Normal` with Octahedral N & exact SGGX alpha)!
    gStorageImages[pc.out_albedo_u][px] = packGbufAlbedo(albedo, s.shading, s.metal);
    gStorageImages[pc.out_normal_u][px] = packGbufNormal(s.n, filteredRough, is_voxel_brick, g.vox_ndf_alpha);
    gStorageImages[pc.out_motion_u][px] = surfaceMotion(cam, inst, pixel_ndc, g.previous_position, part_slot, eff_mat_idx);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_pbr(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<SHADING_PBR>(groupID, gtid);
}

[shader("compute")] [numthreads(64, 1, 1)]
void cs_pbr_extended(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    resolveMaterial<MATERIAL_PBR_EXTENDED>(groupID, gtid);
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
