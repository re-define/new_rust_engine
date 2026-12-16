// Composite physical atmosphere, screen-space lighting and froxel fog.
import common;

struct EffectsPush {
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint64_t atmosphere_bda;
    uint resolved_lighting_slot;
    uint sky_view_slot;
    uint sky_aerial_slot;
    uint vol_fog_slot;
    uint out_hdr_slot;
    uint width;
    uint height;
    uint _pad0;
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
    float core = exp2(-0.72 * dot(d, d) / variance) * (r*r / variance);
    float3 tint = lerp(float3(0.61, 0.78, 1.), float3(1., 0.87, 0.68), float(h >> 30u)/3.);
    return tint * core * (0.11 + 1.55 * flux * flux);
}

float3 sampleSkyViewPhysical(uint skyview_slot, float3 dir, float3 sun_dir, float3 moon_dir, float pixelAngle) {
    float3 d = normalize(dir);
    float az = atan2(d.z, d.x);
    if (az < 0.0) az += 6.283185307;
    float u = az / 6.283185307;
    float elev = asin(clamp(d.y, -1.0, 1.0));
    float e_norm = elev / 1.5707963;
    float v = (e_norm < 0.0)
        ? 0.5 - 0.5 * sqrt(saturate(-e_norm))
        : 0.5 + 0.5 * sqrt(saturate(e_norm));
    float3 sky = gTextures[skyview_slot].SampleLevel(gSamplers[3], float2(u, clamp(v, 0.005, 0.995)), 0).rgb;

    // Analytic limb-darkened Solar & Lunar discs + high-altitude starfield at night!
    float sun_elev = sun_dir.y;
    float day_t = smoothstep(-0.12, 0.25, sun_elev);
    float sun_dot = max(dot(d, normalize(sun_dir)), 0.0);
    float sun_disc = smoothstep(0.99945, 0.99988, sun_dot) * 22.0;
    float3 sun_col = lerp(float3(1.0, 0.44, 0.16), float3(1.0, 0.95, 0.86), smoothstep(0.0, 0.35, sun_elev));
    sky += sun_col * sun_disc * smoothstep(-0.04, 0.06, sun_elev);

    float moon_dot = max(dot(d, normalize(moon_dir)), 0.0);
    float moon_disc = smoothstep(0.9992, 0.9997, moon_dot) * 4.2;
    sky += float3(0.62, 0.76, 1.0) * moon_disc * smoothstep(-0.04, 0.14, moon_dir.y);

    if (day_t < 0.5 && d.y > 0.05) {
        sky += starRadiance(float2(u, e_norm), d.y, pixelAngle)
            * smoothstep(0.05, 0.32, d.y) * (1.0 - smoothstep(0.0, 0.5, day_t));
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

float4 sampleVolFogTrilinear(uint vol_slot, float2 uv, float view_z) {
    float z_norm = log(max(view_z, VF_Z_NEAR) / VF_Z_NEAR) / log(VF_Z_FAR / VF_Z_NEAR);
    float slice_f = clamp(z_norm * float(VF_D) - 0.5, 0.0, float(VF_D) - 1.0);
    uint s0 = uint(floor(slice_f));
    uint s1 = min(s0 + 1u, VF_D - 1u);
    float f = slice_f - float(s0);

    float2 inset = 0.5 / float2(VF_W, VF_H);
    float2 cuv = clamp(uv, inset, 1.0 - inset);
    float2 uv0 = (float2(s0 % VF_SIDE, s0 / VF_SIDE) + cuv) / float(VF_SIDE);
    float2 uv1 = (float2(s1 % VF_SIDE, s1 / VF_SIDE) + cuv) / float(VF_SIDE);
    float4 v0 = gTextures[vol_slot].SampleLevel(gSamplers[3], uv0, 0);
    float4 v1 = gTextures[vol_slot].SampleLevel(gSamplers[3], uv1, 0);
    return lerp(v0, v1, f);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float2 uv = (float2(tid.xy) + 0.5) / float2(pc.width, pc.height);
    float2 ndc = uv * 2.0 - 1.0;
    float4 far_w = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
    float3 view_dir = normalize(far_w.xyz / max(abs(far_w.w), 1e-5));

    float3 sun_dir = cam.sun_dir_and_hour.xyz;
    float3 moon_dir = cam.moon_dir_and_wind.xyz;

    float3 pos = float3(0.0);
    bool is_sky = !reconstructWorldPosFromVis64(cam, pc.vis64_bda, tid.xy, uint2(pc.width, pc.height), pos);

    float pixelAngle = 2. / (float(pc.height) * abs(cam.proj[1][1]));
    float4 surface=0;
    if(!is_sky)surface=gTextures[pc.resolved_lighting_slot].Load(int3(tid.xy,0));
    float3 lit=is_sky?sampleSkyViewPhysical(pc.sky_view_slot,view_dir,sun_dir,moon_dir,pixelAngle):surface.rgb;

    if (pc.atmosphere_bda != 0) {
        GpuAtmosphereParams atmo = *(GpuAtmosphereParams*)pc.atmosphere_bda;
        if (atmo.mist_density_and_globals.z > 0.5) {
            float ap_w = saturate(atmo.fog_albedo_and_aerial.w);
            if (!is_sky && ap_w > 0.001) {
                // 1. Long-Range Physical Rayleigh + Mie 3D Aerial Perspective LUT (`0..32 km`)!
                float dist_m = length(pos);
                float dist_km = dist_m * 0.001;
                float aerial_fade = smoothstep(0.06, 0.25, dist_km);
                if (aerial_fade > 0.001) {
                    float4 ap = sampleAerialLutTrilinear(pc.sky_aerial_slot, uv, dist_km);
                    float t_eff = lerp(1.0, ap.a, aerial_fade * ap_w);
                    lit = lit * t_eff + ap.rgb * (aerial_fade * ap_w);
                }
            }

            // A shallow haze has horizontal optical depth. Never obscure the
            // ground directly under a high camera. At full extinction match the
            // sky along *this* ray, before applying the shared near fog.
            float4 band = atmo.horizon_haze;
            if (!is_sky && band.y > band.x) {
                float aloft = smoothstep(12., 150., cam.camera_world_pos.y);
                float end = band.y + band.z * aloft;
                float start = band.x + band.z * aloft * 0.52;
                float range = length(pos.xz);
                if (range > start) {
                    float3 backdrop = sampleSkyViewPhysical(pc.sky_view_slot, view_dir, sun_dir, moon_dir, pixelAngle);
                    float attenuation = smoothstep(start, end, range);
                    lit = lerp(lit, backdrop, attenuation);
                }
            }

            // 2. Near/Mid `160×90×64` Froxel Volumetric Fog (VSM God-Rays + Local Light Shafts + Participating Medium)!
            float view_z = is_sky ? VF_Z_FAR : max(-mul(cam.view, float4(pos, 1.0)).z, VF_Z_NEAR);
            float4 vf = sampleVolFogTrilinear(pc.vol_fog_slot, uv, min(view_z, VF_Z_FAR));
            lit = lit * vf.a + vf.rgb;
        }
    }

    gStorageImages[pc.out_hdr_slot][tid.xy] = float4(max(lit, 0.0), is_sky ? 0.0 : max(1.0,surface.a));
}
