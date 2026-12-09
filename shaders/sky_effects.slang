// Modular Effects Pass: 24-hour Celestial Sky Dome + Aerial Perspective Fog + Screen Outline
import common;

struct EffectsPush {
    uint64_t camera_bda;
    uint resolved_lighting_slot;
    uint gbuf_pos_slot;
    uint gbuf_normal_slot;
    uint out_hdr_slot;
    uint width;
    uint height;
    uint enable_aerial_fog;
};

[[vk::push_constant]] ConstantBuffer<EffectsPush> pc;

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
    if (dot(nrm.xyz, nrm.xyz) < 0.01) {
        gStorageImages[pc.out_hdr_slot][tid.xy] = float4(skyCol, 0.0);
        return;
    }

    float3 lit = gTextures[pc.resolved_lighting_slot].Load(int3(tid.xy, 0)).rgb;
    float3 pos = gTextures[pc.gbuf_pos_slot].Load(int3(tid.xy, 0)).xyz;
    float dist = length(pos);

    if (pc.enable_aerial_fog != 0u) {
        // Gentle horizon perspective starting past 120m so distant lit & shadowed HLOD proxies retain vivid lighting contrast
        float fogDist = max(dist - 120.0, 0.0);
        float fogDensity = 0.00050;
        float fog = 1.0 - exp(-fogDist * fogDensity);
        float3 horizonSky = evalCelestialSky(normalize(float3(viewDir.x, max(viewDir.y, 0.04), viewDir.z)), sunDir, moonDir, hour, false);
        lit = lerp(lit, horizonSky, saturate(fog * 0.42));
    }

    gStorageImages[pc.out_hdr_slot][tid.xy] = float4(lit, 1.0);
}
