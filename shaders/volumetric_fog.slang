// 160 × 90 × 64 Froxel Volumetric Fog Pipeline (`volumetric_fog.slang`, ported from UE5 `VolumetricFog.usf`).
// Packed into a standard bindless 2D `1280 × 720` (`8 × 8` tiles of `160 × 90` froxels) RGBA16F atlas:
// - `cs_inject`: Dispatched `[20, 12, 64]`. Computes height-exponential fog + Kovir alpine cliff mist,
//   evaluates VSM shadowed sun/moon Henyey-Greenstein phase in-scattering (genuine volumetric god-rays!),
//   and loops ONLY over local lights in the matching 3D Clustered LightGrid froxel!
// - `cs_integrate`: Dispatched `[20, 12, 1]`. Front-to-back exponential transmittance integration across
//   slices `z = 0..63`, storing `(in_scatter.rgb, transmittance)` in `vol_fog_integrated`!
import common;

struct VolFogPush {
    uint64_t camera_bda;
    uint64_t lights_bda;
    uint64_t light_grid_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_mapping_bda;
    uint64_t sky_sh_bda;
    uint64_t atmosphere_bda;
    uint vsm_pool_slot;
    uint in_fog_slot;
    uint out_fog_slot;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<VolFogPush> pc;

static const uint VF_W = 160u;
static const uint VF_H = 90u;
static const uint VF_D = 64u;
static const float VF_Z_NEAR = 1.0;
static const float VF_Z_FAR  = 650.0;

static const uint LG_DIM_X = 16u;
static const uint LG_DIM_Y = 10u;
static const uint LG_DIM_Z = 24u;
static const uint LG_STRIDE = 32u;
static const float LG_Z_NEAR = 0.25;
static const float LG_Z_FAR  = 650.0;

uint2 froxelToAtlasPx(uint3 coord) {
    uint tx = coord.z & 7u;
    uint ty = coord.z >> 3u;
    return uint2(tx * VF_W + coord.x, ty * VF_H + coord.y);
}

float sliceToDepth(float z_idx) {
    return VF_Z_NEAR * pow(VF_Z_FAR / VF_Z_NEAR, z_idx / float(VF_D));
}

float hgPhase(float cos_t, float g) {
    float g2 = g * g;
    float d = max(1.0 + g2 - 2.0 * g * cos_t, 1e-3);
    return (1.0 - g2) / (4.0 * 3.14159265 * pow(d, 1.5));
}

float hash31(int3 p) {
    uint3 q = uint3(p) * uint3(1597334677u, 3812015801u, 2798796415u);
    uint n = (q.x ^ q.y ^ q.z) * 1597334677u;
    n = (n ^ (n >> 16u)) * 0x45d9f3bu;
    n ^= (n >> 16u);
    return float(n & 0x00FFFFFFu) * (1.0 / 16777216.0);
}

float vnoise3(float3 p) {
    float3 fl = floor(p);
    int3 i = int3(fl);
    float3 f = saturate(p - fl);
    f = f * f * (3.0 - 2.0 * f);
    float n000 = hash31(i + int3(0, 0, 0));
    float n100 = hash31(i + int3(1, 0, 0));
    float n010 = hash31(i + int3(0, 1, 0));
    float n110 = hash31(i + int3(1, 1, 0));
    float n001 = hash31(i + int3(0, 0, 1));
    float n101 = hash31(i + int3(1, 0, 1));
    float n011 = hash31(i + int3(0, 1, 1));
    float n111 = hash31(i + int3(1, 1, 1));
    float nx00 = lerp(n000, n100, f.x);
    float nx10 = lerp(n010, n110, f.x);
    float nx01 = lerp(n001, n101, f.x);
    float nx11 = lerp(n011, n111, f.x);
    return lerp(lerp(nx00, nx10, f.y), lerp(nx01, nx11, f.y), f.z);
}

float sampleVsmShadowAtPoint(GpuVsmFrame f, uint* mapping, float3 abs_wp) {
    float3 q_sun = mul(f.world_to_sun, float4(abs_wp, 1.0)).xyz;
    uint first_l = vsmFirstLevel(f, q_sun.xy);
    uint n = f.limits.x;
    for (uint l = first_l; l < VSM_LEVELS; ++l) {
        int2 lp;
        float2 puv;
        if (!vsmPageCoords(f, q_sun.xy, l, lp, puv)) continue;
        uint vid = l * (n * n) + uint(lp.y) * n + uint(lp.x);
        uint packed = mapping[vid];
        uint slot = packed & 0xFFFFu;
        if (slot == 0u) continue;
        uint phys = slot - 1u;
        uint y_off = ((packed & 0x10000u) != 0u) ? 2048u : 0u;
        int2 tile_origin = int2(int((phys % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS), int((phys / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS + y_off));
        int2 tc = clamp(int2(puv * float(VSM_PAGE_TEXELS)), int2(0, 0), int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1));
        float occ_z = gTextures[pc.vsm_pool_slot].Load(int3(tile_origin + tc, 0)).r;
        return ((q_sun.z + 0.55) >= occ_z) ? 1.0 : 0.0;
    }
    return 1.0;
}

// =============================================================================
// Pass 1: Material + Direct VSM God-Rays + Clustered Local Light Scattering (`cs_inject`)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_inject(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= VF_W || tid.y >= VF_H || tid.z >= VF_D) return;
    uint2 dst_px = froxelToAtlasPx(tid);

    if (pc.atmosphere_bda == 0) {
        gStorageImages[pc.out_fog_slot][dst_px] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    GpuAtmosphereParams atmo = *(GpuAtmosphereParams*)pc.atmosphere_bda;
    if (atmo.mist_density_and_globals.z <= 0.5) {
        gStorageImages[pc.out_fog_slot][dst_px] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float2 uv = (float2(tid.xy) + 0.5) / float2(VF_W, VF_H);
    float2 ndc = uv * 2.0 - 1.0;

    float4 far_w = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
    float3 view_dir = normalize(far_w.xyz / max(abs(far_w.w), 1e-5));
    float3 view_fwd = normalize(float3(cam.view[2][0], cam.view[2][1], cam.view[2][2]));
    float cos_fwd = max(abs(dot(view_dir, view_fwd)), 0.25);

    float z0 = sliceToDepth(float(tid.z));
    float z1 = sliceToDepth(float(tid.z + 1u));
    float view_z = 0.5 * (z0 + z1);
    float ray_t = view_z / cos_fwd;

    float3 rel_pos = view_dir * ray_t;
    float3 abs_pos = rel_pos + cam.camera_world_pos.xyz;

    // 1. Generic data-driven height-exponential participating medium + optional altitude mist band
    float base_density = max(atmo.fog_height_params.x, 0.0);
    float height_density = max(atmo.fog_height_params.y, 0.0);
    float base_height_m = atmo.fog_height_params.z;
    float height_falloff = max(atmo.fog_height_params.w, 0.0);
    float h_decay = exp(-max(abs_pos.y - base_height_m, 0.0) * height_falloff);
    float density = base_density + height_density * h_decay;

    float mist_density = atmo.mist_density_and_globals.x;
    if (mist_density > 1e-6) {
        float half_h = max(atmo.mist_band_params.y, 1.0);
        float band = exp(-pow((abs_pos.y - atmo.mist_band_params.x) / half_h, 2.0));
        float mist_dist = smoothstep(atmo.mist_band_params.z, max(atmo.mist_band_params.w, atmo.mist_band_params.z + 1.0), ray_t);
        if (band > 0.05 && mist_dist > 0.001) {
            float t_anim = cam.camera_world_pos.w;
            float n = vnoise3(abs_pos * float3(0.0038, 0.011, 0.0038) + float3(t_anim * 0.012, 0.0, -t_anim * 0.008));
            density += saturate((n - 0.52) * 3.0) * band * mist_dist * mist_density;
        }
    }
    float3 albedo = atmo.fog_albedo_and_aerial.rgb;

    if (density <= 1e-6) {
        gStorageImages[pc.out_fog_slot][dst_px] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    // 2. Directional Sun/Moon Shadowed In-Scattering (VSM God-Rays!) + SkyLight Ambient Floor
    float3 sun_dir = normalize(cam.sun_dir_and_hour.xyz);
    float3 moon_dir = normalize(cam.moon_dir_and_wind.xyz);
    float day_t = smoothstep(-0.10, 0.25, sun_dir.y);
    float3 L_dir = (sun_dir.y >= 0.04) ? sun_dir : moon_dir;

    float vsm_vis = 1.0;
    if (pc.vsm_frame_bda != 0 && pc.vsm_mapping_bda != 0 && pc.vsm_pool_slot != 0xFFFFFFFFu) {
        GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
        vsm_vis = sampleVsmShadowAtPoint(f, (uint*)pc.vsm_mapping_bda, abs_pos);
    }

    float3 sun_trans = (pc.sky_sh_bda != 0) ? ((float4*)pc.sky_sh_bda)[9].rgb : float3(1.0, 0.92, 0.82);
    float3 amb_sky = (pc.sky_sh_bda != 0)
        ? max(((float4*)pc.sky_sh_bda)[0].rgb * 0.282095, float3(0.02, 0.03, 0.05))
        : lerp(float3(0.03, 0.05, 0.09), float3(0.28, 0.42, 0.56), day_t);

    float phase = hgPhase(dot(view_dir, L_dir), clamp(atmo.mist_density_and_globals.w, -0.9, 0.9));
    float3 dir_col = (sun_dir.y >= 0.04)
        ? (sun_trans * (3.2 * day_t))
        : (float3(0.18, 0.26, 0.44) * smoothstep(-0.05, 0.18, moon_dir.y));

    float3 scatter = (amb_sky * 0.55 + dir_col * phase * vsm_vis * 2.2) * albedo;

    // 3. Clustered LightGrid Local Point/Spot/Area Volumetric Glow (`O(k)` cluster lookup!)
    if (pc.light_grid_bda != 0 && pc.lights_bda != 0) {
        uint gx = min(uint(uv.x * float(LG_DIM_X)), LG_DIM_X - 1u);
        uint gy = min(uint(uv.y * float(LG_DIM_Y)), LG_DIM_Y - 1u);
        float z_norm = log(max(view_z, LG_Z_NEAR) / LG_Z_NEAR) / log(LG_Z_FAR / LG_Z_NEAR);
        uint gz = min(uint(max(z_norm, 0.0) * float(LG_DIM_Z)), LG_DIM_Z - 1u);
        uint c_off = ((gz * LG_DIM_Y + gy) * LG_DIM_X + gx) * LG_STRIDE;

        uint* grid = (uint*)pc.light_grid_bda;
        GpuLight* lights = (GpuLight*)pc.lights_bda;
        uint cnt = min(grid[c_off], LG_STRIDE - 1u);
        for (uint k = 0u; k < cnt; ++k) {
            GpuLight l = lights[grid[c_off + 1u + k]];
            float3 to_l = l.pos_and_range.xyz - rel_pos;
            float d2 = dot(to_l, to_l);
            float rng = max(l.pos_and_range.w, 0.2);
            if (d2 >= rng * rng) continue;
            float d = sqrt(max(d2, 0.04));
            float sw = saturate(1.0 - pow(d / rng, 4.0));
            float att = (sw * sw) / (d2 + 1.5);
            float l_phase = hgPhase(dot(view_dir, to_l / d), 0.45);
            scatter += l.color_and_power.rgb * (l.color_and_power.w * att * l_phase * 2.8) * albedo;
        }
    }

    gStorageImages[pc.out_fog_slot][dst_px] = float4(scatter * density, density);
}

// =============================================================================
// Pass 2: Front-to-Back Exponential Optical-Depth Integration (`cs_integrate`)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_integrate(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= VF_W || tid.y >= VF_H) return;

    float3 accum = float3(0.0);
    float trans = 1.0;

    for (uint z = 0u; z < VF_D; ++z) {
        uint2 px = froxelToAtlasPx(uint3(tid.xy, z));
        float4 s = gTextures[pc.in_fog_slot].Load(int3(px, 0));
        float3 scat = s.rgb;
        float sigma_t = max(s.a, 0.0);

        float z0 = sliceToDepth(float(z));
        float z1 = sliceToDepth(float(z + 1u));
        float step_m = max(z1 - z0, 0.05);

        float slice_t = exp(-sigma_t * step_m);
        float3 slice_scat = (sigma_t > 1e-6)
            ? (scat * ((1.0 - slice_t) / sigma_t))
            : (scat * step_m);

        accum += trans * slice_scat;
        trans *= slice_t;
        gStorageImages[pc.out_fog_slot][px] = float4(accum, saturate(trans));
    }
}
