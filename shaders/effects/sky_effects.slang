// Composite physical atmosphere and screen-space lighting.
import core.common;
#include "core/weather.slang"
#include "core/camera_response.slang"
#include "core/noise.slang"

struct EffectsPush {
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint64_t atmosphere_bda;
    uint64_t stylized_bda;
    uint resolved_lighting_slot;
    uint sky_view_slot;
    uint sky_aerial_slot;
    uint out_hdr_slot;
    uint width;
    uint height;
};

[[vk::push_constant]] ConstantBuffer<EffectsPush> pc;

// A jittered star inside a spherical cell. Integrate its footprint over a
// pixel so a subpixel emitter cannot alternate between full white and black.
float3 starRadiance(float2 uv, float height, float pixelAngle) {
    float2 at = uv * float2(512.0, 128.0);
    uint2 tile = uint2(floor(at));
    uint h = mixBits(tile.y * 512u + tile.x);
    if ((h & 63u) != 0u) return 0;
    float2 center = 0.24 + 0.52 * float2((h >> 6u) & 255u, (h >> 14u) & 255u) / 255.;
    float2 d = frac(at) - center;
    d.x *= max(0.24, sqrt(saturate(1. - height * height)));
    float pix = pixelAngle * (512. / 6.2831853);
    float flux = float((h >> 22u) & 255u) / 255.;
    float r = 0.028 + 0.044 * flux;
    float variance = r*r + 0.18*pix*pix;
    float d2 = dot(d, d);
    if (d2 > 20.0 * variance) return 0;
    float core = exp2(-0.72 * d2 / variance) * (r*r / variance);
    float3 tint = lerp(float3(0.61, 0.78, 1.), float3(1., 0.87, 0.68), float(h >> 30u)/3.);
    return tint * core * (0.11 + 1.55 * flux * flux);
}

float3 sampleSkyViewPhysical(GpuCamera cam, uint slot, float3 d, float pixelAngle, out bool skyLight) {
    float3 sky=sampleSkyViewDir(slot,d);
    float3 key=cam.shadow_direction_radius.xyz;
    float disk=diskResponse(length(d-key),cam.shadow_direction_radius.w,pixelAngle);
    skyLight = disk > 0;
    if (skyLight)
        sky+=((float4*)cam.skySh)[9].rgb*disk*cloudVisibility(cam,0,key);
    float day=smoothstep(-0.12,0.25,cam.sun_dir_and_hour.y);
    if(day<0.5 && d.y>0.05) {
        float2 uv=float2(skyCoords(d).x,asin(saturate(d.y))/1.5707963);
        float3 stars=starRadiance(uv,d.y,pixelAngle)*smoothstep(0.05,0.32,d.y)
                     *(1-smoothstep(0.0,0.5,day));
        if (any(stars > 0)) {
            skyLight = true;
            sky += stars * cloudVisibility(cam, 0, d);
        }
    }
    return sky;
}

float4 sampleAerialLutTrilinear(uint aerial_slot, float2 uv, float dist_km) {
    float z_norm = sqrt(saturate(dist_km / 32.0));
    float slice_f = clamp(z_norm * 32.0 - 0.5, 0.0, 31.0);
    uint s0 = uint(floor(slice_f));
    uint s1 = min(s0 + 1u, 31u);
    float f = slice_f - float(s0);

    float2 cuv = clamp(uv, float2(0.016), float2(0.984));
    float2 uv0 = float2((float(s0) + cuv.x) / 32.0, cuv.y);
    float2 uv1 = float2((float(s1) + cuv.x) / 32.0, cuv.y);
    float4 a0 = gTextures[aerial_slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], uv0, 0);
    float4 a1 = gTextures[aerial_slot].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP], uv1, 0);
    return lerp(a0, a1, f);
}

// Sculptural towering cumulus cloud SDF field on horizon panorama coordinates `(az, elev)`.
// `earlyCull == true` skips 3D FBM noise octaves whenever the analytical upper bound proves `dens <= 0`.
float evalCumulusDensity<let earlyCull:bool>(
    float2 q, float coverage, float puffiness, float drift, float s_az, float c_az
) {
    // 7 sculptural multi-lobe cauliflower cloud towers positioned around the horizon
    // (Hero tower at az ≈ +0.02 rises dramatically directly behind the Diving Bell!)
    static const float4 kTowers[7] = {
        float4( 0.02, 0.26, 0.28, 0.44), // Iconic hero cumulus tower behind Diving Bell
        float4(-0.22, 0.16, 0.26, 0.26), // Left shoulder cumulus bank
        float4( 0.34, 0.19, 0.30, 0.29), // Right mid cumulus bank
        float4( 0.68, 0.16, 0.34, 0.26), // Far-right rolling clouds
        float4(-0.56, 0.17, 0.32, 0.28), // Far-left rolling clouds
        float4(-1.05, 0.18, 0.38, 0.30),
        float4( 1.25, 0.17, 0.38, 0.26)
    };
    float minDist2 = 4.0;
    float2 qp = q + float2(drift, 0.0);
    float rxScale = 0.76 + 0.46 * coverage;
    float ryScale = puffiness * (0.68 + 0.50 * coverage);
    [unroll] for (int i = 0; i < 7; ++i) {
        float4 t = kTowers[i];
        float da = qp.x - t.x;
        da -= 6.283185307 * floor((da + 3.141592654) * 0.15915494309);
        float2 p = float2(
            da * rcp(max(t.z * rxScale, 0.05)),
            (qp.y - t.y * puffiness) * rcp(max(t.w * ryScale, 0.05))
        );
        float2 pTop = (p - float2( 0.04,  0.56)) * float2(1.42, 1.32);
        float2 pSideL = (p - float2(-0.46, -0.16)) * float2(1.32, 1.48);
        float2 pSideR = (p - float2( 0.44, -0.14)) * float2(1.28, 1.44);
        float d2 = min(min(dot(p, p), dot(pTop, pTop)), min(dot(pSideL, pSideL), dot(pSideR, pSideR)));
        minDist2 = min(minDist2, d2);
    }
    float d = 1.0 - sqrt(minDist2);
    float elevMask = smoothstep(-0.005, 0.045, q.y);
    float thresh = lerp(0.56, 0.04, saturate(coverage));
    // `fbm3` sums 4 octaves in `[0, 1]` with weights 0.5+0.25+0.125+0.0625 = 0.9375 (< 0.94):
    // max billow delta <= (0.94 - 0.48) * 0.56 = 0.2576, max detail delta <= (0.94 - 0.5) * 0.20 = 0.0880.
    if (earlyCull && (d + 0.3456) * elevMask <= thresh) return -1.0;

    // Seamless 3D cylindrical noise eliminates the `az = +-pi` (+Z meridian) hard discontinuity!
    float billow = fbm3(float3(c_az * 5.8, s_az * 5.8, qp.y * 11.5));
    float cloudBillow = d + (billow - 0.48) * 0.56;
    if (earlyCull && (cloudBillow + 0.0880) * elevMask <= thresh) return -1.0;

    float detail = fbm3(float3(c_az * 15.0 + 4.1, s_az * 15.0 - 2.7, qp.y * 28.0));
    float cloud = cloudBillow + (detail - 0.5) * 0.20;
    return cloud * elevMask - thresh;
}

// Ramp-shaded Ghibli sky & towering cumulus clouds (`CA_Ramp`: directional N·L + cavity AO)
float3 evalStylizedSky(GpuCamera cam, GpuStylizedParams sty, float3 viewDir) {
    float elev = saturate(viewDir.y);
    float3 zenith  = sty.sky_zenith_cloud.rgb;
    float3 horizon = sty.sky_horizon_haze.rgb;
    float3 midSky  = lerp(horizon, zenith, 0.56);

    float tMid = pow(elev, 0.48);
    float tTop = smoothstep(0.14, 0.72, elev);
    float3 sky = lerp(horizon, midSky, saturate(tMid * 1.45));
    sky = lerp(sky, zenith, tTop);

    // Gentle sunlit atmospheric glow toward sun direction
    float3 sunDir = normalize(cam.sun_dir_and_hour.xyz);
    float sunDot = saturate(dot(viewDir, sunDir));
    float s2 = sunDot * sunDot;
    float s4 = s2 * s2;
    float s12 = s4 * s4 * s4;
    float s16 = s4 * s4;
    float s32 = s16 * s16;
    float s64 = s32 * s32;
    float s128 = s64 * s64;
    sky += sty.cloud_lit_params.rgb * (s12 * 0.08 + s128 * 0.25);

    float cov = saturate(sty.sky_zenith_cloud.w);
    if (cov > 0.01 && viewDir.y > 0.004) {
        float az = atan2(viewDir.x, -viewDir.z);
        float2 q = float2(az, viewDir.y);
        float puff = max(sty.cloud_lit_params.w, 0.35);
        float drift = sty.cloud_shadow_drift.w;
        float s_az, c_az;
        sincos(q.x + drift, s_az, c_az);

        float dens = evalCumulusDensity<true>(q, cov, puff, drift, s_az, c_az);
        float alpha = smoothstep(0.0, 0.068, dens);

        if (alpha > 1e-3) {
            // Finite-difference gradient along sun azimuth & elevation -> analytic directional lighting!
            float sunAz = atan2(sunDir.x, -sunDir.z);
            float2 sun2 = normalize(float2(sin(sunAz - az), max(sunDir.y, 0.32)));
            float eps = 0.020;
            float2 qSun = q + sun2 * eps;
            float s_sun, c_sun;
            sincos(qSun.x + drift, s_sun, c_sun);
            float densTowardSun = evalCumulusDensity<false>(qSun, cov, puff, drift, s_sun, c_sun);
            float densUp        = evalCumulusDensity<false>(q + float2(0.0, eps), cov, puff, drift, s_az, c_az);
            float dirLight = saturate(0.50 + (dens - densTowardSun) * 4.4 + (dens - densUp) * 1.8);

            // Cavity / vertical AO channel (G channel darkening in cloud underbelly!)
            float cavityAo = smoothstep(-0.01, 0.20, viewDir.y) * saturate(0.58 + dens * 0.58);
            float rampU = saturate(dirLight * lerp(0.45, 1.0, cavityAo));
            // Crisp painterly 3-stop CA_Ramp color lookup (cool slate shadow -> sky midtone -> crisp white!)
            float3 colShadow = sty.cloud_shadow_drift.rgb;
            float3 colLit    = sty.cloud_lit_params.rgb;
            float3 colMid    = lerp(colShadow, colLit, 0.56);
            float3 cloudCol  = (rampU < 0.50)
                ? lerp(colShadow, colMid, smoothstep(0.16, 0.50, rampU))
                : lerp(colMid, colLit, smoothstep(0.42, 0.80, rampU));
            float rim = (1.0 - saturate(dens * 2.5)) * smoothstep(0.42, 0.88, rampU);
            cloudCol += colLit * (rim * 0.16);

            float horizFade = smoothstep(0.004, 0.065, viewDir.y);
            sky = lerp(sky, cloudCol, alpha * horizFade);
        }

        // Delicate high-altitude stylized cirrus wisps (seamless around full 360 deg azimuth)
        float wispElev = smoothstep(0.16, 0.42, viewDir.y) * (1.0 - smoothstep(0.65, 0.92, viewDir.y));
        if (wispElev > 0.0) {
            float wispAng = az + drift * 0.54;
            float s_w, c_w;
            sincos(wispAng, s_w, c_w);
            float wispN = fbm3(float3(c_w * 2.6, s_w * 2.6, viewDir.y * 8.5));
            float wispMask = smoothstep(0.58, 0.80, wispN) * wispElev * saturate(0.28 + cov * 0.35) * 0.24;
            sky = lerp(sky, lerp(sty.cloud_shadow_drift.rgb, sty.cloud_lit_params.rgb, 0.82), wispMask);
        }
    }
    return sky;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint2 screen_sz = uint2(pc.width, pc.height);
    uint64_t v64 = ((uint64_t*)pc.vis64_bda)[tid.y * pc.width + tid.x];
    bool is_sky = (v64 == 0ull);

    if (is_sky) {
        GpuStylizedParams sty = (pc.stylized_bda != 0) ? *(GpuStylizedParams*)pc.stylized_bda : (GpuStylizedParams)0;
        float stySkyW = saturate(sty.shadow_tint_sky.w);
        float2 uv = (float2(tid.xy) + 0.5) / float2(screen_sz);
        float2 ndc = uv * 2.0 - 1.0;
        float3 view_ray = float3((ndc + cam.jitter_and_flags.xy) / float2(cam.proj[0][0], cam.proj[1][1]), -1.0);
        float3 view_dir = normalize(mul(transpose((float3x3)cam.view), view_ray));
        float pixelAngle = 2. / (float(pc.height) * abs(cam.proj[1][1]));
        bool skyLight = false;
        float3 sky = float3(0.0);
        if (stySkyW < 0.999)
            sky = sampleSkyViewPhysical(cam, pc.sky_view_slot, view_dir, pixelAngle, skyLight);
        if (stySkyW > 0.001) {
            float3 stylizedSky = evalStylizedSky(cam, sty, view_dir);
            sky = (stySkyW >= 0.999) ? stylizedSky : lerp(sky, stylizedSky, stySkyW);
        }
        gStorageImages[pc.out_hdr_slot][tid.xy] = float4(clamp(sky, 0.0, 65504.0), skyLight ? SKY_LIGHT_ALPHA : 0.0);
        return;
    }

    float4 surface = gTextures[pc.resolved_lighting_slot].Load(int3(tid.xy, 0));
    float3 lit = surface.rgb;
    if (pc.atmosphere_bda != 0) {
        GpuAtmosphereParams atmo = *(GpuAtmosphereParams*)pc.atmosphere_bda;
        float ap_w = saturate(atmo.aerial_and_airglow.w);
        float4 band = atmo.horizon_haze;
        bool has_haze = band.y > band.x;
        if (ap_w > 0.001 || has_haze) {
            float rev_z = asfloat(uint(v64 >> 32ull));
            float view_z = cam.cull_limits.w / max(rev_z, 1e-7);
            float2 uv = (float2(tid.xy) + 0.5) / float2(screen_sz);
            float2 ndc = uv * 2.0 - 1.0;
            float3 view_pos = float3((ndc + cam.jitter_and_flags.xy) * (view_z / float2(cam.proj[0][0], cam.proj[1][1])), -view_z);
            float dist_m = length(view_pos);

            // Fast-path near-field geometry (skips inv_view_proj, aerial LUT, and horizon haze!).
            float aloft = has_haze ? smoothstep(12., 150., cam.camera_world_pos.y) : 0.0;
            float haze_start = has_haze ? (band.x + band.z * aloft * 0.52) : 1e9;
            bool need_aerial = ap_w > 0.001 && dist_m > 60.0;
            bool need_haze = has_haze && dist_m > haze_start;

            if (need_aerial) {
                float dist_km = dist_m * 0.001;
                float aerial_fade = smoothstep(0.06, 0.25, dist_km);
                if (aerial_fade > 0.001) {
                    float4 ap = sampleAerialLutTrilinear(pc.sky_aerial_slot, uv, dist_km);
                    float t_eff = lerp(1.0, ap.a, aerial_fade * ap_w);
                    lit = lit * t_eff + ap.rgb * (aerial_fade * ap_w);
                }
            }
            if (need_haze) {
                // `cam.view` is an orthonormal pure rotation (camera at origin).
                float3 pos = mul(transpose((float3x3)cam.view), view_pos);
                float range = length(pos.xz);
                if (range > haze_start) {
                    GpuStylizedParams sty = (pc.stylized_bda != 0) ? *(GpuStylizedParams*)pc.stylized_bda : (GpuStylizedParams)0;
                    float stySkyW = saturate(sty.shadow_tint_sky.w);
                    float end = band.y + band.z * aloft;
                    float3 view_dir = normalize(pos);
                    // Opaque distant geometry blends to physical or stylized horizon mist seamlessly.
                    float3 backdrop = (stySkyW >= 0.999)
                        ? sty.sky_horizon_haze.rgb
                        : ((stySkyW > 0.001)
                            ? lerp(sampleSkyViewDir(pc.sky_view_slot, view_dir), sty.sky_horizon_haze.rgb, stySkyW)
                            : sampleSkyViewDir(pc.sky_view_slot, view_dir));
                    float attenuation = smoothstep(haze_start, end, range) * lerp(1.0, saturate(sty.sky_horizon_haze.w), stySkyW);
                    lit = lerp(lit, backdrop, attenuation);
                }
            }
        }
    }

    gStorageImages[pc.out_hdr_slot][tid.xy] = float4(clamp(lit, 0.0, 65504.0), max(1.0, surface.a));
}
