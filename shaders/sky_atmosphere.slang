// Official UE5-Style Physical SkyAtmosphere 4-LUT Pipeline (Bruneton 2008 / Hillaire 2020)
// + Time-Sliced Real-Time SkyLight L2 SH Irradiance & 4-Band Octahedral GGX Prefiltered IBL!
//
// Five compute entry points sharing exact physical Rayleigh + Mie + Ozone scattering constants:
// 1. `cs_transmittance` (256×64): Optical-depth atmospheric transmittance LUT
// 2. `cs_multiscatter`  (32×32):  Isotropic 2nd+ order multi-scattering factor `psi_ms`
// 3. `cs_skyview`       (192×108): Non-linear elevation physical sky-dome radiance LUT
// 4. `cs_aerial`        (1024×32 = 32×32×32): 3D Camera-Frustum Aerial Perspective volume LUT
// 5. `cs_ibl_capture`   (1 WG SH + 256×128 4-band octahedral specular prefilter): Real-Time SkyLight!
import common;

struct SkyLutPush {
    uint64_t camera_bda;
    uint64_t sky_sh_bda;     // float4[16] L2 Spherical Harmonics + Sun Transmittance
    uint64_t atmosphere_bda; // GpuAtmosphereParams*
    uint transmittance_s;
    uint multiscatter_s;
    uint skyview_s;
    uint out_slot_u;
    uint width;
    uint height;
};

[[vk::push_constant]] ConstantBuffer<SkyLutPush> pc;

// Earth-scale physical atmosphere parameters (kilometers, matching UE5 USkyAtmosphereComponent defaults)
static const float ATMO_R_BOTTOM = 6360.0;
static const float ATMO_R_TOP    = 6460.0;
static const float H_RAYLEIGH    = 8.0;
static const float H_MIE         = 1.2;
static const float3 SIGMA_RAYLEIGH = float3(5.802e-3, 13.558e-3, 33.100e-3);
static const float3 SIGMA_OZONE    = float3(0.650e-3, 1.881e-3, 0.085e-3);
static const float  SIGMA_MIE_SCAT = 3.996e-3;
static const float  SIGMA_MIE_EXT  = 4.440e-3;
static const float3 GROUND_ALBEDO  = float3(0.18, 0.20, 0.22);
static const float  SUN_IRRADIANCE = 9.8;

float atmosphereGroundAltKm() {
    if (pc.atmosphere_bda != 0) {
        return max(((GpuAtmosphereParams*)pc.atmosphere_bda)->mist_density_and_globals.y, 0.01);
    }
    return 0.18;
}

float raySphereIntersectNearest(float3 ro, float3 rd, float r) {
    float b = dot(ro, rd);
    float c = dot(ro, ro) - r * r;
    float d = b * b - c;
    if (d < 0.0) return -1.0;
    float s = sqrt(d);
    float t0 = -b - s;
    float t1 = -b + s;
    if (t0 >= 0.0) return t0;
    return (t1 >= 0.0) ? t1 : -1.0;
}

void sampleMedium(float h_km, out float3 sigma_s_ray, out float sigma_s_mie, out float3 sigma_t) {
    float h = max(h_km, 0.0);
    float d_ray = exp(-h / H_RAYLEIGH);
    float d_mie = exp(-h / H_MIE);
    float d_ozo = max(0.0, 1.0 - abs(h - 25.0) / 15.0);
    sigma_s_ray = SIGMA_RAYLEIGH * d_ray;
    sigma_s_mie = SIGMA_MIE_SCAT * d_mie;
    sigma_t = sigma_s_ray + float3(SIGMA_MIE_EXT * d_mie) + SIGMA_OZONE * d_ozo;
}

float rayleighPhase(float cos_theta) {
    return (3.0 / (16.0 * 3.14159265)) * (1.0 + cos_theta * cos_theta);
}

float miePhaseHG(float cos_theta, float g) {
    float g2 = g * g;
    float denom = max(1.0 + g2 - 2.0 * g * cos_theta, 1e-4);
    return (1.0 - g2) / (4.0 * 3.14159265 * pow(denom, 1.5));
}

float2 transmittanceUv(float r_km, float mu) {
    float H = sqrt(max(ATMO_R_TOP * ATMO_R_TOP - ATMO_R_BOTTOM * ATMO_R_BOTTOM, 1.0));
    float rho = sqrt(max(r_km * r_km - ATMO_R_BOTTOM * ATMO_R_BOTTOM, 0.0));
    float d_min = ATMO_R_TOP - r_km;
    float d_max = rho + H;
    float disc = max(r_km * r_km * (mu * mu - 1.0) + ATMO_R_TOP * ATMO_R_TOP, 0.0);
    float d = max(0.0, -r_km * mu + sqrt(disc));
    float u = saturate((d - d_min) / max(d_max - d_min, 1e-4));
    float v = saturate(rho / max(H, 1e-4));
    return float2(u, v);
}

float3 sampleTransmittance(uint trans_slot, float r_km, float mu) {
    float2 uv = transmittanceUv(clamp(r_km, ATMO_R_BOTTOM + 0.01, ATMO_R_TOP - 0.01), clamp(mu, -1.0, 1.0));
    return gTextures[trans_slot].SampleLevel(gSamplers[3], uv, 0).rgb;
}

float3 sampleMultiScatter(uint ms_slot, float r_km, float mu_sun) {
    float u = saturate(mu_sun * 0.5 + 0.5);
    float v = saturate((r_km - ATMO_R_BOTTOM) / (ATMO_R_TOP - ATMO_R_BOTTOM));
    return gTextures[ms_slot].SampleLevel(gSamplers[3], float2(u, v), 0).rgb;
}

// =============================================================================
// 1. Transmittance LUT (256 × 64)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_transmittance(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    float2 uv = (float2(tid.xy) + 0.5) / float2(pc.width, pc.height);

    float H = sqrt(ATMO_R_TOP * ATMO_R_TOP - ATMO_R_BOTTOM * ATMO_R_BOTTOM);
    float rho = uv.y * H;
    float r = sqrt(rho * rho + ATMO_R_BOTTOM * ATMO_R_BOTTOM);
    float d_min = ATMO_R_TOP - r;
    float d_max = rho + H;
    float d = d_min + uv.x * (d_max - d_min);
    float mu = (d <= 1e-4) ? 1.0 : clamp((H * H - rho * rho - d * d) / max(2.0 * r * d, 1e-4), -1.0, 1.0);

    float3 ro = float3(0.0, r, 0.0);
    float3 rd = float3(sqrt(max(1.0 - mu * mu, 0.0)), mu, 0.0);

    const int STEPS = 32;
    float dt = d / float(STEPS);
    float3 od = float3(0.0);
    for (int i = 0; i < STEPS; ++i) {
        float3 p = ro + rd * ((float(i) + 0.5) * dt);
        float h = length(p) - ATMO_R_BOTTOM;
        float3 sr, st;
        float sm;
        sampleMedium(h, sr, sm, st);
        od += st * dt;
    }
    float3 trans = exp(-od);
    gStorageImages[pc.out_slot_u][tid.xy] = float4(trans, 1.0);
}

// =============================================================================
// 2. Multi-Scattering LUT (32 × 32, Hillaire 2020 isotropic 2nd+ order factor)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_multiscatter(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    float2 uv = (float2(tid.xy) + 0.5) / float2(pc.width, pc.height);
    float mu_sun = uv.x * 2.0 - 1.0;
    float r = ATMO_R_BOTTOM + uv.y * (ATMO_R_TOP - ATMO_R_BOTTOM);
    float3 ro = float3(0.0, max(r, ATMO_R_BOTTOM + 0.05), 0.0);
    float3 sun_dir = float3(sqrt(max(1.0 - mu_sun * mu_sun, 0.0)), mu_sun, 0.0);

    // 16 uniform Fibonacci sphere directions × 16 march steps -> smooth isotropic f_ms & L_2nd
    const int DIRS = 16;
    const int STEPS = 16;
    const float GOLDEN = 2.39996323;
    float3 lum_total = float3(0.0);
    float3 fms_total = float3(0.0);

    for (int d_i = 0; d_i < DIRS; ++d_i) {
        float y = 1.0 - (float(d_i) + 0.5) * (2.0 / float(DIRS));
        float rad = sqrt(max(1.0 - y * y, 0.0));
        float phi = float(d_i) * GOLDEN;
        float3 rd = float3(cos(phi) * rad, y, sin(phi) * rad);

        float t_ground = raySphereIntersectNearest(ro, rd, ATMO_R_BOTTOM);
        float t_top = raySphereIntersectNearest(ro, rd, ATMO_R_TOP);
        float t_max = (t_ground > 0.0) ? t_ground : max(t_top, 0.1);
        float dt = t_max / float(STEPS);

        float3 thr = float3(1.0);
        float3 l_dir = float3(0.0);
        float3 f_dir = float3(0.0);
        for (int s = 0; s < STEPS; ++s) {
            float3 p = ro + rd * ((float(s) + 0.5) * dt);
            float pr = length(p);
            float3 up = p / max(pr, 1e-4);
            float3 sr, st;
            float sm;
            sampleMedium(pr - ATMO_R_BOTTOM, sr, sm, st);
            float3 scat = sr + float3(sm);
            float3 step_t = exp(-st * dt);

            float3 sun_t = sampleTransmittance(pc.transmittance_s, pr, dot(up, sun_dir));
            float hit_g = (raySphereIntersectNearest(p, sun_dir, ATMO_R_BOTTOM) > 0.0) ? 0.0 : 1.0;
            float3 scat_int = (1.0 - step_t) / max(st, float3(1e-5));
            l_dir += thr * (scat * (1.0 / (4.0 * 3.14159265)) * sun_t * hit_g) * scat_int;
            f_dir += thr * (scat * (1.0 / (4.0 * 3.14159265))) * scat_int;
            thr *= step_t;
        }
        if (t_ground > 0.0) {
            float3 pg = ro + rd * t_ground;
            float3 up = normalize(pg);
            float ndl = saturate(dot(up, sun_dir));
            float3 sun_t = sampleTransmittance(pc.transmittance_s, ATMO_R_BOTTOM + 0.02, dot(up, sun_dir));
            l_dir += thr * (GROUND_ALBEDO / 3.14159265) * sun_t * ndl;
        }
        lum_total += l_dir * (1.0 / float(DIRS));
        fms_total += f_dir * (1.0 / float(DIRS));
    }

    float3 psi_ms = lum_total / max(float3(1.0) - fms_total * 0.92, float3(0.08));
    gStorageImages[pc.out_slot_u][tid.xy] = float4(psi_ms, 1.0);
}

// Shared single + multi-scattering raymarch helper used by SkyView & Aerial Perspective LUTs!
void integrateAtmosphereSegment(
    float3 ro, float3 rd, float t_max, float3 sun_dir, float3 moon_dir,
    int steps, bool include_ground_term,
    out float3 out_scatter, out float3 out_trans
) {
    float dt = t_max / float(steps);
    float cos_sun = dot(rd, sun_dir);
    float cos_moon = dot(rd, moon_dir);
    float p_ray_s = rayleighPhase(cos_sun);
    float p_mie_s = miePhaseHG(cos_sun, 0.78);
    float p_ray_m = rayleighPhase(cos_moon);
    float p_mie_m = miePhaseHG(cos_moon, 0.70);

    float sun_vis_w = smoothstep(-0.14, 0.06, sun_dir.y);
    float moon_vis_w = smoothstep(-0.08, 0.16, moon_dir.y) * (1.0 - sun_vis_w * 0.75);

    float3 lum = float3(0.0);
    float3 thr = float3(1.0);

    for (int i = 0; i < steps; ++i) {
        float t = (float(i) + 0.45) * dt;
        float3 p = ro + rd * t;
        float pr = length(p);
        float3 up = p / max(pr, 1e-4);
        float3 sr, st;
        float sm;
        sampleMedium(pr - ATMO_R_BOTTOM, sr, sm, st);

        float3 step_t = exp(-st * dt);
        float3 scat_int = (1.0 - step_t) / max(st, float3(1e-5));

        float3 sun_t = sampleTransmittance(pc.transmittance_s, pr, dot(up, sun_dir));
        float3 ms = sampleMultiScatter(pc.multiscatter_s, pr, dot(up, sun_dir));
        float sun_hit = (raySphereIntersectNearest(p, sun_dir, ATMO_R_BOTTOM) > 0.0) ? 0.0 : 1.0;

        float3 s_sun = (sr * p_ray_s + float3(sm * p_mie_s)) * sun_t * sun_hit + (sr + float3(sm)) * ms;
        float3 in_scat = s_sun * (SUN_IRRADIANCE * sun_vis_w);

        // Gentle physical lunar Rayleigh/Mie scattering so 24h night skies remain richly lit!
        if (moon_vis_w > 0.001) {
            float3 moon_t = sampleTransmittance(pc.transmittance_s, pr, dot(up, moon_dir));
            float3 s_moon = (sr * p_ray_m + float3(sm * p_mie_m)) * moon_t;
            in_scat += s_moon * (float3(0.32, 0.48, 0.85) * moon_vis_w * 1.15);
        }

        // Subtle starlight / night airglow floor
        in_scat += (sr + float3(sm)) * float3(0.0035, 0.0065, 0.0145);

        lum += thr * in_scat * scat_int;
        thr *= step_t;
    }

    if (include_ground_term) {
        float3 pg = ro + rd * t_max;
        float3 up = normalize(pg);
        float ndl = saturate(dot(up, sun_dir));
        float3 sun_t = sampleTransmittance(pc.transmittance_s, ATMO_R_BOTTOM + 0.02, dot(up, sun_dir));
        lum += thr * (GROUND_ALBEDO / 3.14159265) * sun_t * ndl * (SUN_IRRADIANCE * sun_vis_w * 0.45);
    }

    out_scatter = lum;
    out_trans = thr;
}

// =============================================================================
// Integrate one sky ray up to the ground or the top of the atmosphere.
float3 skyRay(float3 origin, float2 azimuth, float elevation, float3 sunDir, float3 moonDir) {
    float2 flat = azimuth * cos(elevation);
    float3 dir = float3(flat.x, sin(elevation), flat.y);
    float ground = raySphereIntersectNearest(origin, dir, ATMO_R_BOTTOM);
    bool hit = ground > 0.;
    float end = hit ? ground : max(raySphereIntersectNearest(origin, dir, ATMO_R_TOP), 1.);
    float3 scatter, trans;
    integrateAtmosphereSegment(origin, dir, end, sunDir, moonDir, 24, hit, scatter, trans);
    return scatter;
}

// 3. SkyView LUT (192 × 108, Hillaire 2020 non-linear horizon elevation mapping!)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_skyview(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float2 uv = (float2(tid.xy) + 0.5) / float2(pc.width, pc.height);

    // Azimuth [0, 2pi] + non-linear elevation concentrating resolution right along the horizon!
    float azimuth = uv.x * 6.283185307;
    float v_signed = (uv.y < 0.5)
        ? -pow(1.0 - 2.0 * uv.y, 2.0)
        :  pow(2.0 * uv.y - 1.0, 2.0);
    float elev = v_signed * 1.5707963;
    float2 az = float2(cos(azimuth), sin(azimuth));
    float cam_h_km = clamp(cam.camera_world_pos.y * 0.001 + atmosphereGroundAltKm(), 0.05, 20.0);
    float3 ro = float3(0.0, ATMO_R_BOTTOM + cam_h_km, 0.0);
    float3 sun_dir = normalize(cam.sun_dir_and_hour.xyz);
    float3 moon_dir = normalize(cam.moon_dir_and_wind.xyz);

    // At grazing incidence the endpoint can jump from a few kilometres of
    // ground fog to the entire atmosphere. Resolve a smooth optical transition
    // in the LUT so the sky, probes and geometry see the same horizon.
    float dip = -acos(ATMO_R_BOTTOM / ro.y);
    float width = 0.074;
    float3 scatter;
    if (abs(elev - dip) < width) {
        float3 below = skyRay(ro, az, dip - width, sun_dir, moon_dir);
        float3 above = skyRay(ro, az, dip + width, sun_dir, moon_dir);
        scatter = lerp(below, above, smoothstep(dip-width, dip+width, elev));
    } else {
        scatter = skyRay(ro, az, elev, sun_dir, moon_dir);
    }
    if (pc.atmosphere_bda != 0) {
        GpuAtmosphereParams atmo = *(GpuAtmosphereParams*)pc.atmosphere_bda;
        float glow = atmo.horizon_haze.w * (1. - smoothstep(-0.14, 0.08, sun_dir.y));
        // Diffuse light scattered upwards by a populated horizon. This is part
        // of the sky radiance, also seen by probes and distant surfaces.
        float grazing = exp2(-5.5 * abs(sin(elev) + 0.07));
        scatter += glow * grazing * atmo.fog_albedo_and_aerial.rgb;
    }
    gStorageImages[pc.out_slot_u][tid.xy] = float4(scatter, 1.0);
}

// =============================================================================
// 4. Camera-Frustum 3D Aerial Perspective LUT (`32×32×32` packed as `1024×32` 2D atlas!)
//    Each slice `z in 0..31` spans `0..32 km` quadratically, storing `(in_scatter.rgb, avg_transmittance)`.
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_aerial(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    uint slice_z = tid.x / 32u;
    uint sx = tid.x % 32u;
    uint sy = tid.y;
    float2 uv = (float2(sx, sy) + 0.5) / 32.0;
    float2 ndc = uv * 2.0 - 1.0;

    float4 far_w = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
    float3 rd = normalize(far_w.xyz / max(abs(far_w.w), 1e-5));

    float z_norm = (float(slice_z) + 0.5) / 32.0;
    float dist_km = z_norm * z_norm * 32.0; // Quadratic depth distribution: 30m precision near camera up to 32km!

    float cam_h_km = clamp(cam.camera_world_pos.y * 0.001 + atmosphereGroundAltKm(), 0.05, 20.0);
    float3 ro = float3(0.0, ATMO_R_BOTTOM + cam_h_km, 0.0);
    float3 sun_dir = normalize(cam.sun_dir_and_hour.xyz);
    float3 moon_dir = normalize(cam.moon_dir_and_wind.xyz);

    float3 scatter, trans;
    integrateAtmosphereSegment(ro, rd, max(dist_km, 0.02), sun_dir, moon_dir, 12, false, scatter, trans);
    float avg_t = dot(trans, float3(0.333333));
    gStorageImages[pc.out_slot_u][tid.xy] = float4(scatter, saturate(avg_t));
}

// Helper: sample SkyView LUT for any world direction
float3 sampleSkyViewDir(uint skyview_slot, float3 dir) {
    float3 d = normalize(dir);
    float az = atan2(d.z, d.x);
    if (az < 0.0) az += 6.283185307;
    float u = az / 6.283185307;
    float elev = asin(clamp(d.y, -1.0, 1.0));
    float e_norm = elev / 1.5707963;
    float v = (e_norm < 0.0)
        ? 0.5 - 0.5 * sqrt(saturate(-e_norm))
        : 0.5 + 0.5 * sqrt(saturate(e_norm));
    return gTextures[skyview_slot].SampleLevel(gSamplers[3], float2(u, clamp(v, 0.005, 0.995)), 0).rgb;
}

// =============================================================================
// 5A. Real-Time SkyLight L2 Spherical Harmonics Integration (`sky_sh_bda`: 9×RGB + SunTransmittance!)
//     Dispatched `[1, 1, 1]` with `[numthreads(64, 1, 1)]` (64 Fibonacci directions -> ~0.005 ms!)
// =============================================================================
groupshared float3 sSh[9][64];

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_ibl_sh(uint lane : SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    const float GOLDEN = 2.39996323;
    float y = 1.0 - (float(lane) + 0.5) * (2.0 / 64.0);
    float rad = sqrt(max(1.0 - y * y, 0.0));
    float phi = float(lane) * GOLDEN;
    float3 d = float3(cos(phi) * rad, y, sin(phi) * rad);

    float3 rad_col;
    if (d.y >= -0.02) {
        rad_col = sampleSkyViewDir(pc.skyview_s, d);
    } else {
        // Physically tinted terrain bounce below horizon scaled by sun zenith irradiance!
        float day_t = smoothstep(-0.12, 0.25, cam.sun_dir_and_hour.y);
        float3 zen = sampleSkyViewDir(pc.skyview_s, float3(0.0, 1.0, 0.0));
        rad_col = lerp(float3(0.015, 0.022, 0.036), float3(0.14, 0.14, 0.12) + zen * 0.22, day_t);
    }

    float w = 4.0 * 3.14159265 / 64.0;
    float3 L = rad_col * w;
    // Standard Ramamoorthi 2001 L2 SH basis weighted by cosine convolution factors (A0=pi, A1=2pi/3, A2=pi/4) / pi
    sSh[0][lane] = L * (0.282095 * 1.0);
    sSh[1][lane] = L * (0.488603 * d.y * 0.666667);
    sSh[2][lane] = L * (0.488603 * d.z * 0.666667);
    sSh[3][lane] = L * (0.488603 * d.x * 0.666667);
    sSh[4][lane] = L * (1.092548 * d.x * d.y * 0.25);
    sSh[5][lane] = L * (1.092548 * d.y * d.z * 0.25);
    sSh[6][lane] = L * (0.315392 * (3.0 * d.z * d.z - 1.0) * 0.25);
    sSh[7][lane] = L * (1.092548 * d.x * d.z * 0.25);
    sSh[8][lane] = L * (0.546274 * (d.x * d.x - d.y * d.y) * 0.25);
    GroupMemoryBarrierWithGroupSync();

    if (lane < 9u) {
        float3 sum = float3(0.0);
        for (uint k = 0u; k < 64u; ++k) {
            sum += sSh[lane][k];
        }
        ((float4*)pc.sky_sh_bda)[lane] = float4(sum, 1.0);
    } else if (lane == 9u) {
        float cam_h_km = clamp(cam.camera_world_pos.y * 0.001 + atmosphereGroundAltKm(), 0.05, 20.0);
        float3 sun_t = sampleTransmittance(pc.transmittance_s, ATMO_R_BOTTOM + cam_h_km, cam.sun_dir_and_hour.y);
        ((float4*)pc.sky_sh_bda)[9] = float4(sun_t, 1.0);
    }
}

// =============================================================================
// 5B. Time-Sliced 4-Band Octahedral GGX Specular Prefilter Env Map (`256×64` = 4 × `64×64` bands!)
//     Band `b = tid.x / 64` corresponds to roughness `0.05, 0.35, 0.68, 0.96`.
//     Time-slices 1 band per frame (on frame >= 4; renders all 4 bands on frames 0..3!) -> 0.015 ms!
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_ibl_prefilter(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint band = tid.x / 64u;
    uint frame_idx = cam.screen_and_counts.w;
    bool reset_hist = (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) != 0u;
    if (!reset_hist && (frame_idx & 3u) != band) return; // Time-sliced 1 roughness band / frame!

    uint lx = tid.x % 64u;
    uint ly = tid.y;
    float2 oct_uv = ((float2(lx, ly) + 0.5) / 64.0) * 2.0 - 1.0;
    float3 N = octDecode(oct_uv);

    const float BAND_ROUGH[4] = { 0.06, 0.35, 0.68, 0.96 };
    float rough = BAND_ROUGH[min(band, 3u)];
    float a2 = max(rough * rough * rough * rough, 0.0004);
    float3x3 t2w = buildTangentBasis(N);
    float day_t = smoothstep(-0.12, 0.25, cam.sun_dir_and_hour.y);
    float3 zen = sampleSkyViewDir(pc.skyview_s, float3(0.0, 1.0, 0.0));
    float3 ground_col = lerp(float3(0.015, 0.022, 0.036), float3(0.14, 0.14, 0.12) + zen * 0.22, day_t);

    const uint SAMPLES = 16u;
    const float GOLDEN = 2.39996323;
    float3 acc = float3(0.0);
    float w_tot = 0.0;

    for (uint i = 0u; i < SAMPLES; ++i) {
        float u1 = (float(i) + 0.5) / float(SAMPLES);
        float u2 = frac(float(i) * 0.61803399 + 0.13);
        float cos_t = sqrt(saturate((1.0 - u1) / max(1.0 + (a2 - 1.0) * u1, 1e-4)));
        float sin_t = sqrt(max(1.0 - cos_t * cos_t, 0.0));
        float phi = u2 * 6.283185307;
        float3 H_local = float3(cos(phi) * sin_t, sin(phi) * sin_t, cos_t);
        float3 H = normalize(mul(H_local, t2w));
        float3 L = normalize(2.0 * dot(N, H) * H - N);
        float ndl = max(dot(N, L), 0.0);
        if (ndl > 0.0) {
            float3 sample_c = (L.y >= -0.02) ? sampleSkyViewDir(pc.skyview_s, L) : ground_col;
            acc += sample_c * ndl;
            w_tot += ndl;
        }
    }
    float3 out_c = acc / max(w_tot, 1e-4);
    gStorageImages[pc.out_slot_u][tid.xy] = float4(out_c, 1.0);
}
