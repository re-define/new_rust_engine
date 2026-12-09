// Modular Effects Pass: 24-hour Celestial Sky Dome + Aerial Perspective Fog +
// Kovir Alpine Valley Height Fog + Depth-Aware Ray-Marched Cliffside Mountain Cloud Mist!
import common;

struct EffectsPush {
    uint64_t camera_bda;
    uint resolved_lighting_slot;
    uint gbuf_pos_slot;
    uint gbuf_normal_slot;
    uint out_hdr_slot;
    uint width;
    uint height;
    uint enable_aerial_fog; // 0 = off, 1 = standard aerial fog, 2 = alpine valley height fog + cliff cloud mist
};

[[vk::push_constant]] ConstantBuffer<EffectsPush> pc;

float hash31(float3 p) {
    p = frac(p * float3(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yxz + 33.33);
    return frac((p.x + p.y) * p.z);
}

float vnoise3(float3 p) {
    float3 i = floor(p);
    float3 f = frac(p);
    f = f * f * (3.0 - 2.0 * f);
    float n000 = hash31(i + float3(0, 0, 0));
    float n100 = hash31(i + float3(1, 0, 0));
    float n010 = hash31(i + float3(0, 1, 0));
    float n110 = hash31(i + float3(1, 1, 0));
    float n001 = hash31(i + float3(0, 0, 1));
    float n101 = hash31(i + float3(1, 0, 1));
    float n011 = hash31(i + float3(0, 1, 1));
    float n111 = hash31(i + float3(1, 1, 1));
    float nx00 = lerp(n000, n100, f.x);
    float nx10 = lerp(n010, n110, f.x);
    float nx01 = lerp(n001, n101, f.x);
    float nx11 = lerp(n011, n111, f.x);
    return lerp(lerp(nx00, nx10, f.y), lerp(nx01, nx11, f.y), f.z);
}

float cloudFbm(float3 p) {
    float v = 0.0;
    float a = 0.52;
    for (int k = 0; k < 3; ++k) {
        v += a * vnoise3(p);
        p = p * 2.04 + float3(13.7, 7.3, 21.1);
        a *= 0.48;
    }
    return v;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    float2 uv = (float2(tid.xy) + 0.5) / float2(pc.width, pc.height);
    float2 ndc = uv * 2.0 - 1.0;
    float4 farW = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
    float3 viewDir = normalize(farW.xyz / max(abs(farW.w), 1e-5));

    float3 sunDir = cam.sun_dir_and_hour.xyz;
    float3 moonDir = cam.moon_dir_and_wind.xyz;
    float hour = cam.sun_dir_and_hour.w;
    float3 skyCol = evalCelestialSky(viewDir, sunDir, moonDir, hour, true);

    float4 nrm = gTextures[pc.gbuf_normal_slot].Load(int3(tid.xy, 0));
    bool is_sky = dot(nrm.xyz, nrm.xyz) < 0.01;
    float3 pos = gTextures[pc.gbuf_pos_slot].Load(int3(tid.xy, 0)).xyz;
    float dist = is_sky ? 2400.0 : length(pos);
    float3 lit = is_sky ? skyCol : gTextures[pc.resolved_lighting_slot].Load(int3(tid.xy, 0)).rgb;

    if (pc.enable_aerial_fog == 1u && !is_sky) {
        // Gentle horizon perspective starting past 120m so distant lit & shadowed HLOD proxies retain vivid lighting contrast
        float fogDist = max(dist - 120.0, 0.0);
        float fogDensity = 0.00050;
        float fog = 1.0 - exp(-fogDist * fogDensity);
        float3 horizonSky = evalCelestialSky(normalize(float3(viewDir.x, max(viewDir.y, 0.04), viewDir.z)), sunDir, moonDir, hour, false);
        lit = lerp(lit, horizonSky, saturate(fog * 0.42));
    } else if (pc.enable_aerial_fog == 2u) {
        // Kovir Alpine Valley Atmosphere:
        // 1. Cold blue-teal exponential height fog settled in the glacial valley & fjord
        float dayT = smoothstep(-0.10, 0.25, sunDir.y);
        float sunForward = pow(max(dot(viewDir, normalize(sunDir)), 0.0), 6.0);
        float3 valleyFogCol = lerp(
            float3(0.03, 0.06, 0.11),
            lerp(float3(0.28, 0.44, 0.56), float3(0.74, 0.64, 0.54), sunForward * 0.42),
            dayT
        );
        if (!is_sky) {
            float worldY = pos.y + cam.camera_world_pos.y;
            float heightDecay = exp(-max(worldY - 6.0, 0.0) * 0.0095);
            float valleyFog = 1.0 - exp(-max(dist - 90.0, 0.0) * (0.00028 + 0.00082 * heightDecay));
            lit = lerp(lit, valleyFogCol, saturate(valleyFog * 0.72));
        }

        // 2. Depth-aware 8-step Ray-Marched Cliffside Mountain Cloud Mist (clinging around y = 55..175m!)
        float t_anim = cam.camera_world_pos.w;
        float march_max = min(dist, 1950.0);
        float march_min = 140.0;
        if (march_max > march_min) {
            float jitter = frac(sin(dot(float2(tid.xy), float2(12.9898, 78.233))) * 43758.5453);
            const int STEPS = 8;
            float step_len = (march_max - march_min) / float(STEPS);
            float trans = 1.0;
            float3 cloud_accum = float3(0.0);
            float3 sun_cloud_col = lerp(float3(0.10, 0.15, 0.24), float3(1.05, 0.98, 0.92), dayT);
            float3 amb_cloud_col = lerp(float3(0.04, 0.08, 0.14), float3(0.56, 0.68, 0.80), dayT);
            float phase = 0.45 + 0.55 * pow(max(dot(viewDir, normalize(sunDir)), 0.0), 4.0);

            [unroll]
            for (int i = 0; i < STEPS; ++i) {
                float ray_t = march_min + (float(i) + jitter) * step_len;
                float3 wp = cam.camera_world_pos.xyz + viewDir * ray_t;
                // Band concentrated along mid-cliff faces (y = 65..220m), billowing mountain clouds clinging to crags!
                float band = exp(-pow((wp.y - 132.0) / 56.0, 2.0));
                if (band > 0.04) {
                    float wall_bias = smoothstep(70.0, 380.0, abs(wp.x) + abs(wp.z) * 0.22);
                    float3 q = wp * float3(0.0034, 0.0095, 0.0034) + float3(t_anim * 0.012, 0.0, -t_anim * 0.008);
                    float n = cloudFbm(q);
                    float dens = saturate((n - 0.45) * 3.4) * band * (0.48 + 0.52 * wall_bias);
                    if (dens > 0.002) {
                        float alpha = 1.0 - exp(-dens * step_len * 0.0062);
                        float top_lit = saturate((wp.y - 68.0) / 85.0);
                        float3 sc = lerp(amb_cloud_col, sun_cloud_col, top_lit * 0.65 + phase * 0.35);
                        cloud_accum += trans * sc * alpha;
                        trans *= (1.0 - alpha);
                    }
                }
            }
            lit = lit * trans + cloud_accum;
        }
    }

    gStorageImages[pc.out_hdr_slot][tid.xy] = float4(lit, is_sky ? 0.0 : 1.0);
}
