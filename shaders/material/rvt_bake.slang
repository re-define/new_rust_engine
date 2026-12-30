// UE6-modeled Runtime Virtual Texture (RVT) GPU Tile Baker (`vs_rvt_bake`, `fs_rvt_bake`, `cs_rvt_finalize`)
//
// Pass A (`vs_rvt_bake` + `fs_rvt_bake`): Top-down orthographic rasterization of `MAT_FLAG_RVT_WRITER`
// meshes into a `136×136` bordered scratch MRT (`Color`, `NormalRough`, `Height` + Reverse-Z `Depth`),
// invoking the engine's exact shared `evaluateSurface()` in `material_eval.slang`.
//
// Pass B (`cs_rvt_finalize`): Composites dynamic & static world-space `GpuRvtStamp` overlays
// (snow footprints with displaced rims, color decals, track grooves, height sculpts) and writes
// the finalized `136×136` tile directly into the persistent physical RVT atlases.
import core.common;
import core.virtual_texture;
#define RVT_BAKE_PASS 1
#include "material/material_eval.slang"

struct RvtRasterPush {
    uint64_t vis_frame_bda;
    float4   tile_bounds;   // xy = bordered_min_xz, zw = (1 / bordered_span_x, 1 / bordered_span_z)
    float2   height_bounds; // x = min_y, y = max_y
    uint     instance_idx;
    uint     pad0;
};

struct GpuRvtFinalizeJob {
    float4 tile_bounds;       // xy = bordered_min_xz, zw = bordered_span_xz
    uint   dst_color_u;       // 0xFFFFFFFF if volume has no surface stack
    uint   dst_normal_u;
    uint   dst_height_u;      // 0xFFFFFFFF if volume has no height stack
    uint   phys_origin_x;
    uint   phys_origin_y;
    uint   scratch_origin_x;
    uint   scratch_origin_y;
    uint   stamp_count_and_vol; // low 16: stamp_count, high 16: volume_bit
};

struct RvtFinalizeBatchPush {
    uint64_t stamps_bda;
    uint64_t jobs_bda;
    uint     scratch_color_slot;
    uint     scratch_normal_slot;
    uint     scratch_height_slot;
    uint     job_offset;
};

[[vk::push_constant]] ConstantBuffer<RvtRasterPush> pc_rast;

struct RvtVsOut {
    float4 clip_pos : SV_Position;
    [[vk::location(0)]] float3 world_rel : TEXCOORD0;
    [[vk::location(1)]] float3 world_nrm : TEXCOORD1;
    [[vk::location(2)]] float2 uv        : TEXCOORD2;
    [[vk::location(3)]] nointerpolation uint material_idx : TEXCOORD3;
    [[vk::location(4)]] nointerpolation uint tint_packed  : TEXCOORD4;
};

struct RvtFsOut {
    float4 color        : SV_Target0; // sRGB basecolor + coat/mask
    float4 normal_rough : SV_Target1; // oct_normal.xy * 0.5 + 0.5, roughness, metallic
    float4 height_disp  : SV_Target2; // base_world_height_m, disp_delta_m (0), cavity_ao (1), valid (1)
};

float2 encodeOctNormal01(float3 n) {
    return octEncode(n) * 0.5 + 0.5;
}

[shader("vertex")]
RvtVsOut vs_rvt_bake(uint vertex_id : SV_VertexID) {
    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc_rast.vis_frame_bda;
    GpuCamera cam = *(GpuCamera*)vf.camera_bda;
    GpuDrawInstance inst = ((GpuDrawInstance*)vf.instances_bda)[pc_rast.instance_idx];
    GpuMeshTableEntry mesh = instMesh(inst, cam);
    VertexData v = ((VertexData*)mesh.vertex_bda)[vertex_id];

    float3 local_pos = v.pos;
    float3 local_nrm = unpackVertexNormal(v.oct_normal);
    float4x4 model_rel = instModelRel(inst, cam);
    float3 rel_wp = mul(model_rel, float4(local_pos, 1.0)).xyz;
    float3 abs_wp = rel_wp + cam.camera_world_pos.xyz;
    float3 wn = normalize(mul(normalMatrix((float3x3)model_rel), local_nrm));

    float2 tile_uv = (abs_wp.xz - pc_rast.tile_bounds.xy) * pc_rast.tile_bounds.zw;
    float2 ndc_xy = tile_uv * 2.0 - 1.0;
    float h_span = max(pc_rast.height_bounds.y - pc_rast.height_bounds.x, 1.0);
    // Reverse-Z: map `[min_y, max_y]` into `(0.001, 0.999)` without vertex-stage `saturate` clamping
    // so hardware clips cleanly and geometry at `min_y` still passes `CompareOp::Greater` (> 0.0).
    float ndc_z = 0.001 + ((abs_wp.y - pc_rast.height_bounds.x) / h_span) * 0.998;

    RvtVsOut o;
    o.clip_pos = float4(ndc_xy, ndc_z, 1.0);
    o.world_rel = rel_wp;
    o.world_nrm = wn;
    o.uv = v.uv;
    o.material_idx = instMaterialIdx(inst);
    o.tint_packed = inst.tint_packed;
    return o;
}

[shader("fragment")]
RvtFsOut fs_rvt_bake(RvtVsOut inp) {
    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc_rast.vis_frame_bda;
    // Keep the RVT raster pass strictly read-only on global buffers (feedback is driven by main/ray passes).
    vf.svt_feedback_bda = 0;
    GpuCamera cam = *(GpuCamera*)vf.camera_bda;
    GpuMaterial mat = ((GpuMaterial*)vf.materials_bda)[inp.material_idx];

    float3 tint = unpackColorU8x4(inp.tint_packed).rgb;
    SurfaceData s = (SurfaceData)0;
    s.p = inp.world_rel;
    s.n = normalize(inp.world_nrm);
    s.uv = inp.uv;
    s.base = mat.base_color.rgb * tint;
    s.rough = clamp(mat.pbr_params.y, 0.06, 0.99);
    s.metal = saturate(mat.pbr_params.x);
    s.opacity = mat.base_color.w;
    s.emission = mat.emissive_and_coat.rgb;

    float3 ddx_wp = ddx(inp.world_rel);
    float3 ddy_wp = ddy(inp.world_rel);
    float2 ddx_uv = ddx(inp.uv);
    float2 ddy_uv = ddy(inp.uv);
    uint shading = uint(round(mat.pbr_params.w));
    uint2 px = uint2(inp.clip_pos.xy);

    // Cache the dry surface only when the mask fits UNORM and no authored
    // program or scale operation has to run after the coat.
    bool liveCoat = shading == SHADING_TOON && liveGroundPalette(mat);
    if (liveCoat) mat.extra_slots.w &= ~MAT_FLAG_TOP_COAT;

    // Evaluate the authored surface (4-layer triplanar terrain, stylized FBM palette, road, decal).
    evaluateSurface<MATERIAL_BIN_COUNT>(
        cam, vf, mat, shading,
        float3(0.0, 1.0, 0.0), ddx_wp, ddy_wp, ddx_uv, ddy_uv,
        px, false, 1.0, 0.5,
        float3(1.0), float2(0.7, 0.0), s
    );

    float3 abs_wp = inp.world_rel + cam.camera_world_pos.xyz;
    float coatMask = 0.0;
    if (liveCoat) {
        GpuWorldSurfaceParams ws = *(GpuWorldSurfaceParams*)vf.world_surface_bda;
        coatMask = paletteCoatMask(abs_wp, s.n.y, ws) * mat.emissive_and_coat.w;
    }
    RvtFsOut o;
    o.color = float4(linearToSrgb(saturate(s.base)), coatMask);
    o.normal_rough = float4(encodeOctNormal01(s.n), saturate(s.rough), saturate(s.metal));
    o.height_disp = float4(abs_wp.y, 0.0, 1.0, 1.0);
    return o;
}

// =============================================================================
// Pass B: Batched World Stamp Compositing & Finalization of Up to 32 `136×136` Tiles
// =============================================================================
[[vk::push_constant]] ConstantBuffer<RvtFinalizeBatchPush> pc_fin;

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_rvt_finalize(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= 136u || tid.y >= 136u) return;

    GpuRvtFinalizeJob job = ((GpuRvtFinalizeJob*)pc_fin.jobs_bda)[pc_fin.job_offset + tid.z];
    int2 src_px = int2(job.scratch_origin_x + tid.x, job.scratch_origin_y + tid.y);

    float4 col_srgb = gTextures[pc_fin.scratch_color_slot].Load(int3(src_px, 0));
    float4 nrm_rm   = gTextures[pc_fin.scratch_normal_slot].Load(int3(src_px, 0));
    float4 h_pack   = gTextures[pc_fin.scratch_height_slot].Load(int3(src_px, 0));

    float3 albedo = float3(0.0);
    bool albedo_dirty = false;
    float coatMask = col_srgb.a;
    float2 oct_n  = (h_pack.w > 0.5) ? nrm_rm.xy : encodeOctNormal01(float3(0.0, 1.0, 0.0));
    float rough   = nrm_rm.z;
    float metal   = nrm_rm.w;
    float base_y  = h_pack.x;
    float disp_y  = h_pack.y;
    float cav_ao  = (h_pack.w > 0.5) ? h_pack.z : 1.0;
    float valid   = h_pack.w;

    uint stamp_count = job.stamp_count_and_vol & 0xFFFFu;
    uint volume_bit  = job.stamp_count_and_vol >> 16u;

    if (pc_fin.stamps_bda != 0 && stamp_count > 0u) {
        float2 tile_uv = (float2(tid.xy) + 0.5) * (1.0 / 136.0);
        float2 wxz = job.tile_bounds.xy + tile_uv * job.tile_bounds.zw;
        GpuRvtStamp* stamps = (GpuRvtStamp*)pc_fin.stamps_bda;
        for (uint i = 0u; i < stamp_count; ++i) {
            GpuRvtStamp st = stamps[i];
            uint mask = uint(st.meta.y + 0.5);
            if ((mask & volume_bit) == 0u) continue;

            float2 d = wxz - st.center_extents.xy;
            float max_r = max(st.center_extents.z, st.center_extents.w) * 2.0;
            if (dot(d, d) > max_r * max_r) continue;

            float2 fwd = st.dir_strength.xy;
            float2 side = float2(-fwd.y, fwd.x);
            float along = dot(d, fwd);
            float across = dot(d, side);
            float2 q = float2(along / max(st.center_extents.z, 0.02), across / max(st.center_extents.w, 0.02));
            float r = length(q);
            uint kind = uint(st.meta.x + 0.5);

            if (kind == RVT_STAMP_SNOW_FOOTPRINT) {
                float pit_depth = st.dir_strength.z; // negative meters
                float rim_height = st.dir_strength.w; // positive meters
                float ao_str = st.meta.z;
                if (r < 1.0) {
                    if (!albedo_dirty) { albedo = srgbToLinear(col_srgb.rgb); albedo_dirty = true; }
                    float pit = pow(saturate(1.0 - r * r), 0.80);
                    disp_y = min(disp_y, pit_depth * pit);
                    cav_ao = min(cav_ao, 1.0 - ao_str * pit);
                    float3 pigment = lerp(albedo, float3(1.0), coatMask) * st.color_rough.rgb;
                    albedo = lerp(albedo, pigment, pit * 0.65);
                    coatMask *= 1.0 - pit * 0.65;
                    if (st.color_rough.w >= 0.0) rough = lerp(rough, st.color_rough.w, pit * 0.6);
                } else if (r < 1.85) {
                    float u = (r - 1.0) / 0.85;
                    float rim = pow(sin(u * 3.14159265), 1.15) * rim_height;
                    if (disp_y >= -0.02) {
                        disp_y = max(disp_y, rim);
                    }
                }
            } else if (kind == RVT_STAMP_COLOR_DECAL) {
                if (r < 1.0) {
                    if (!albedo_dirty) { albedo = srgbToLinear(col_srgb.rgb); albedo_dirty = true; }
                    float soft = saturate(st.dir_strength.w);
                    float w = (1.0 - smoothstep(1.0 - soft, 1.0, r)) * saturate(st.dir_strength.z);
                    albedo = lerp(albedo, st.color_rough.rgb, w);
                    if (st.color_rough.w >= 0.0) rough = lerp(rough, st.color_rough.w, w);
                }
            } else if (kind == RVT_STAMP_TRACK_GROOVE) {
                // Oriented capsule rut with twin tire/hoof troughs or single furrow + mud darkening
                float ax = abs(along) - max(st.center_extents.z - st.center_extents.w, 0.0);
                float dist_seg = length(float2(max(ax, 0.0), across)) / max(st.center_extents.w, 0.04);
                if (dist_seg < 1.0) {
                    if (!albedo_dirty) { albedo = srgbToLinear(col_srgb.rgb); albedo_dirty = true; }
                    float pit = pow(saturate(1.0 - dist_seg * dist_seg), 0.85);
                    disp_y = min(disp_y, st.dir_strength.z * pit);
                    cav_ao = min(cav_ao, 1.0 - st.meta.z * pit);
                    albedo = lerp(albedo, albedo * st.color_rough.rgb, pit * 0.72);
                    coatMask *= 1.0 - pit * 0.72;
                    if (st.color_rough.w >= 0.0) rough = lerp(rough, st.color_rough.w, pit * 0.75);
                } else if (dist_seg < 1.65) {
                    float u = (dist_seg - 1.0) / 0.65;
                    float berm = sin(u * 3.14159265) * st.dir_strength.w;
                    if (disp_y >= -0.01) disp_y = max(disp_y, berm);
                }
            } else if (kind == RVT_STAMP_HEIGHT_SCULPT) {
                if (r < 1.0) {
                    float w = pow(saturate(1.0 - r * r), 1.2);
                    disp_y += st.dir_strength.z * w;
                    cav_ao = min(cav_ao, 1.0 - st.meta.z * w);
                }
            }
        }
    }

    uint2 dst = uint2(job.phys_origin_x + tid.x, job.phys_origin_y + tid.y);
    if (job.dst_color_u != 0xFFFFFFFFu) {
        float3 out_srgb = albedo_dirty ? linearToSrgb(saturate(albedo)) : col_srgb.rgb;
        gStorageImages[job.dst_color_u][dst] = float4(out_srgb, rvtSurfaceAlpha(valid, coatMask));
    }
    if (job.dst_normal_u != 0xFFFFFFFFu) {
        gStorageImages[job.dst_normal_u][dst] = float4(oct_n, saturate(rough), saturate(metal));
    }
    if (job.dst_height_u != 0xFFFFFFFFu) {
        gStorageImages[job.dst_height_u][dst] = float4(base_y, disp_y, cav_ao, valid);
    }
}
