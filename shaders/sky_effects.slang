// Composite physical atmosphere and screen-space lighting.
import common;
#include "weather.slang"

struct EffectsPush {
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint64_t atmosphere_bda;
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

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint2 screen_sz = uint2(pc.width, pc.height);
    uint64_t v64 = ((uint64_t*)pc.vis64_bda)[tid.y * pc.width + tid.x];
    bool is_sky = (v64 == 0ull);

    if (is_sky) {
        float2 uv = (float2(tid.xy) + 0.5) / float2(screen_sz);
        float2 ndc = uv * 2.0 - 1.0;
        float4 far_w = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
        float3 view_dir = normalize(far_w.xyz / max(abs(far_w.w), 1e-5));
        float pixelAngle = 2. / (float(pc.height) * abs(cam.proj[1][1]));
        float3 sky = sampleSkyViewPhysical(cam, pc.sky_view_slot, view_dir, pixelAngle);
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
                // Opaque distant geometry blends to physical sky-view LUT (never renders stars/sun disk over buildings).
                float3 backdrop = sampleSkyViewDir(pc.sky_view_slot, view_dir);
                float attenuation = smoothstep(haze_start, end, range);
                lit = lerp(lit, backdrop, attenuation);
            }
        }
    }

    gStorageImages[pc.out_hdr_slot][tid.xy] = float4(clamp(lit, 0.0, 65504.0), max(1.0, surface.a));
}
