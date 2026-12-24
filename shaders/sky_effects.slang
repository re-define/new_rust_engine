// Composite physical atmosphere and screen-space lighting.
import common;
#include "weather.slang"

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
    uint h = tile.y * 512u + tile.x;
    h ^= h >> 16u;
    h *= 0x7feb352du;
    h ^= h >> 15u;
    h *= 0x846ca68bu;
    h ^= h >> 16u;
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

float3 sampleSkyViewPhysical(GpuCamera cam,uint slot,float3 d,float pixelAngle) {
    float3 sky=sampleSkyViewDir(slot,d);
    float3 key=cam.shadow_direction_radius.xyz;
    float disk=diskResponse(length(d-key),cam.shadow_direction_radius.w,pixelAngle);
    if(disk>0)
        sky+=((float4*)cam.skySh)[9].rgb*disk*cloudVisibility(cam,0,key);
    float day=smoothstep(-0.12,0.25,cam.sun_dir_and_hour.y);
    if(day<0.5 && d.y>0.05) {
        float2 uv=float2(skyCoords(d).x,asin(saturate(d.y))/1.5707963);
        float3 stars=starRadiance(uv,d.y,pixelAngle)*smoothstep(0.05,0.32,d.y)
                     *(1-smoothstep(0.0,0.5,day));
        if(any(stars>0)) sky+=stars*cloudVisibility(cam,0,d);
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
    float4 a0 = gTextures[aerial_slot].SampleLevel(gSamplers[3], uv0, 0);
    float4 a1 = gTextures[aerial_slot].SampleLevel(gSamplers[3], uv1, 0);
    return lerp(a0, a1, f);
}

// Smooth 2D value noise & painterly cauliflower FBM for Ramp-shaded stylized Ghibli cumulus clouds.
float styHash21(float2 p) {
    p = frac(p * float2(127.1, 311.7));
    p += dot(p, p + 34.12);
    return frac(p.x * p.y);
}
float styNoise2(float2 p) {
    float2 i = floor(p);
    float2 f = frac(p);
    f = f * f * (3.0 - 2.0 * f);
    float a = styHash21(i);
    float b = styHash21(i + float2(1.0, 0.0));
    float c = styHash21(i + float2(0.0, 1.0));
    float d = styHash21(i + float2(1.0, 1.0));
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}
float styFbm(float2 p) {
    float v = 0.0;
    float a = 0.5;
    float2x2 rot = float2x2(0.80, -0.60, 0.60, 0.80);
    [unroll] for (int i = 0; i < 4; ++i) {
        v += a * styNoise2(p);
        p = mul(rot, p) * 2.04 + float2(3.7, 7.1);
        a *= 0.5;
    }
    return v;
}

// Sculptural towering cumulus cloud SDF field on horizon panorama coordinates `(az, elev)`.
float evalCumulusDensity(float2 q, float coverage, float puffiness, float drift) {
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
    float d = -1.0;
    float2 qp = q + float2(drift, 0.0);
    [unroll] for (int i = 0; i < 7; ++i) {
        float4 t = kTowers[i];
        float da = atan2(sin(qp.x - t.x), cos(qp.x - t.x));
        float rx = t.z * (0.76 + 0.46 * coverage);
        float ry = t.w * puffiness * (0.68 + 0.50 * coverage);
        float2 p = float2(da / max(rx, 0.05), (qp.y - t.y * puffiness) / max(ry, 0.05));
        float lobeMain = 1.0 - length(p);
        float lobeTop  = 1.0 - length((p - float2( 0.04, 0.56)) * float2(1.42, 1.32));
        float lobeSideL = 1.0 - length((p - float2(-0.46,-0.16)) * float2(1.32, 1.48));
        float lobeSideR = 1.0 - length((p - float2( 0.44,-0.14)) * float2(1.28, 1.44));
        float tower = max(max(lobeMain, lobeTop), max(lobeSideL, lobeSideR));
        d = max(d, tower);
    }
    // Crisp cauliflower billow perturbation (Houdini VDB-like sculpted edges!)
    float billow = styFbm(float2(qp.x * 5.8, qp.y * 11.5));
    float detail = styFbm(float2(qp.x * 15.0 + 4.1, qp.y * 28.0));
    float cloud = d + (billow - 0.48) * 0.56 + (detail - 0.5) * 0.20;
    cloud *= smoothstep(-0.005, 0.045, q.y);
    return cloud - lerp(0.56, 0.04, saturate(coverage));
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
    sky += sty.cloud_lit_params.rgb * (pow(sunDot, 12.0) * 0.08 + pow(sunDot, 128.0) * 0.25);

    float cov = saturate(sty.sky_zenith_cloud.w);
    if (cov > 0.01 && viewDir.y > -0.02) {
        float az = atan2(viewDir.x, -viewDir.z);
        float2 q = float2(az, viewDir.y);
        float puff = max(sty.cloud_lit_params.w, 0.35);
        float drift = sty.cloud_shadow_drift.w;

        float dens = evalCumulusDensity(q, cov, puff, drift);
        float alpha = smoothstep(0.0, 0.068, dens);

        if (alpha > 1e-3) {
            // Finite-difference gradient along sun azimuth & elevation -> analytic directional lighting!
            float sunAz = atan2(sunDir.x, -sunDir.z);
            float2 sun2 = normalize(float2(sin(sunAz - az), max(sunDir.y, 0.32)));
            float eps = 0.020;
            float densTowardSun = evalCumulusDensity(q + sun2 * eps, cov, puff, drift);
            float densUp        = evalCumulusDensity(q + float2(0.0, eps), cov, puff, drift);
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

        // Delicate high-altitude stylized cirrus wisps
        float wispElev = smoothstep(0.16, 0.42, viewDir.y) * (1.0 - smoothstep(0.65, 0.92, viewDir.y));
        float wispN = styFbm(float2(az * 2.6 + drift * 1.4, viewDir.y * 8.5));
        float wispMask = smoothstep(0.58, 0.80, wispN) * wispElev * saturate(0.28 + cov * 0.35) * 0.24;
        sky = lerp(sky, lerp(sty.cloud_shadow_drift.rgb, sty.cloud_lit_params.rgb, 0.82), wispMask);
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
    GpuStylizedParams sty = (pc.stylized_bda != 0) ? *(GpuStylizedParams*)pc.stylized_bda : (GpuStylizedParams)0;
    float stySkyW = saturate(sty.shadow_tint_sky.w);

    if (is_sky) {
        float2 uv = (float2(tid.xy) + 0.5) / float2(screen_sz);
        float2 ndc = uv * 2.0 - 1.0;
        float4 far_w = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
        float3 view_dir = normalize(far_w.xyz / max(abs(far_w.w), 1e-5));
        float pixelAngle = 2. / (float(pc.height) * abs(cam.proj[1][1]));
        float3 sky = sampleSkyViewPhysical(cam, pc.sky_view_slot, view_dir, pixelAngle);
        if (stySkyW > 0.001) {
            float3 stylizedSky = evalStylizedSky(cam, sty, view_dir);
            sky = lerp(sky, stylizedSky, stySkyW);
        }
        gStorageImages[pc.out_hdr_slot][tid.xy] = float4(clamp(sky, 0.0, 65504.0), 0.0);
        return;
    }

    float4 surface = gTextures[pc.resolved_lighting_slot].Load(int3(tid.xy, 0));
    float3 lit = surface.rgb;
    if (pc.atmosphere_bda != 0) {
        GpuAtmosphereParams atmo = *(GpuAtmosphereParams*)pc.atmosphere_bda;
        float ap_w = saturate(atmo.aerial_and_airglow.w);
        float4 band = atmo.horizon_haze;
        bool has_haze = band.y > band.x;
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
                float end = band.y + band.z * aloft;
                float3 view_dir = normalize(pos);
                // Opaque distant geometry blends to physical or stylized horizon mist seamlessly.
                float3 backdrop = (stySkyW > 0.001)
                    ? lerp(sampleSkyViewDir(pc.sky_view_slot, view_dir), sty.sky_horizon_haze.rgb, stySkyW)
                    : sampleSkyViewDir(pc.sky_view_slot, view_dir);
                float attenuation = smoothstep(haze_start, end, range) * (stySkyW > 0.001 ? saturate(sty.sky_horizon_haze.w) : 1.0);
                lit = lerp(lit, backdrop, attenuation);
            }
        }
    }

    gStorageImages[pc.out_hdr_slot][tid.xy] = float4(clamp(lit, 0.0, 65504.0), max(1.0, surface.a));
}
