// Official UE5-Style Physical SkyAtmosphere + 3D Aerial Perspective + 160×90×64 Froxel Volumetric Fog Composite
// (`sky_effects.slang`):
// - Samples Bruneton/Hillaire `SkyView` LUT (`192×108`) for physically scattered sky dome + solar/lunar discs + stars!
// - Samples `32×32×32` 3D Aerial Perspective LUT (`1024×32` atlas) for true Rayleigh/Mie mountain depth haze!
// - Trilinearly samples `160×90×64` Froxel Volumetric Fog (`1280×720` atlas) for VSM volumetric god-rays,
//   clustered local light shafts, and Kovir alpine valley/cliff mist!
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

static const float VF_Z_NEAR = 1.0;
static const float VF_Z_FAR  = 650.0;
static const float VF_SLICES = 64.0;

float3 sampleSkyViewPhysical(uint skyview_slot, float3 dir, float3 sun_dir, float3 moon_dir) {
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

    if (day_t < 0.35 && d.y > 0.06) {
        float3 p = floor(d * 260.0);
        float h = frac(sin(dot(p, float3(12.9898, 78.233, 37.719))) * 43758.5453);
        if (h > 0.9965) {
            sky += float3(0.9, 0.95, 1.0) * ((1.0 - day_t * 2.8) * (h - 0.9965) * 480.0);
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
    float4 a0 = gTextures[aerial_slot].SampleLevel(gSamplers[3], uv0, 0);
    float4 a1 = gTextures[aerial_slot].SampleLevel(gSamplers[3], uv1, 0);
    return lerp(a0, a1, f);
}

float4 sampleVolFogTrilinear(uint vol_slot, float2 uv, float view_z) {
    float z_norm = log(max(view_z, VF_Z_NEAR) / VF_Z_NEAR) / log(VF_Z_FAR / VF_Z_NEAR);
    float slice_f = clamp(z_norm * VF_SLICES - 0.5, 0.0, VF_SLICES - 1.0);
    uint s0 = uint(floor(slice_f));
    uint s1 = min(s0 + 1u, uint(VF_SLICES) - 1u);
    float f = slice_f - float(s0);

    float2 cuv = clamp(uv, float2(0.004, 0.006), float2(0.996, 0.994));
    float2 uv0 = (float2(float(s0 & 7u), float(s0 >> 3u)) + cuv) * 0.125;
    float2 uv1 = (float2(float(s1 & 7u), float(s1 >> 3u)) + cuv) * 0.125;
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

    float3 lit = is_sky
        ? sampleSkyViewPhysical(pc.sky_view_slot, view_dir, sun_dir, moon_dir)
        : gTextures[pc.resolved_lighting_slot].Load(int3(tid.xy, 0)).rgb;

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

            // 2. Near/Mid `160×90×64` Froxel Volumetric Fog (VSM God-Rays + Local Light Shafts + Participating Medium)!
            float view_z = is_sky ? VF_Z_FAR : max(-mul(cam.view, float4(pos, 1.0)).z, VF_Z_NEAR);
            float4 vf = sampleVolFogTrilinear(pc.vol_fog_slot, uv, min(view_z, VF_Z_FAR));
            lit = lit * vf.a + vf.rgb;
        }
    }

    gStorageImages[pc.out_hdr_slot][tid.xy] = float4(max(lit, 0.0), is_sky ? 0.0 : 1.0);
}
