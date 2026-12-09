// Shared Bindless + BDA ABI across all modular render passes.
// Descriptor Set 0 (global long-lived BindlessHeap):
//   binding 0: SampledImage2D[]
//   binding 1: StorageImage2D[] (RWTexture2D)
//   binding 2: SamplerState[]   (0=linear, 1=nearest, 2=shadow_cmp)

[[vk::binding(0, 0)]] Texture2D<float4> gTextures[];
[[vk::binding(1, 0)]] RWTexture2D<float4> gStorageImages[];
[[vk::binding(2, 0)]] SamplerState gSamplers[];

struct VertexData {
    float3 pos;
    float _p0;
    float3 normal;
    float _p1;
    float2 uv;
    float2 _p2;
    uint4 joints;
    float4 weights;
};

struct GpuCamera {
    float4x4 view;
    float4x4 proj;
    float4x4 view_proj;
    float4x4 inv_view_proj;
    float4x4 prev_view_proj;
    float4x4 shadow_view_proj;
    float4x4 shadow_view_proj_far;
    float4 frustum_planes[6];  // 5 Reverse-Z main camera frustum planes (L,R,B,T,Near) + pad
    float4 camera_world_pos;   // xyz: world pos, w: time_s
    float4 sun_dir_and_hour;   // xyz: toward sky, w: hour (0..24)
    float4 moon_dir_and_wind;  // xyz: toward sky, w: wind_strength
    float4 sky_and_exposure;   // xyz: zenith tint, w: exposure_ev
    uint4 screen_and_counts;   // x: width, y: height, z: light_count, w: frame_index
    float4 jitter_and_flags;   // xy: jitter_uv, z: taa_blend, w: denoise_mode
};

struct GpuLight {
    float4 pos_and_range;      // xyz: camera-relative pos, w: range
    float4 dir_and_type;       // xyz: normalized aim dir, w: encoded type (0..6)
    float4 color_and_power;    // rgb: linear color, w: intensity
    float4 shape_params;       // x: radius/width, y: height/cos_inner, z: cos_outer/sky_frac, w: two_sided
};

struct GpuMaterial {
    float4 base_color;         // rgba
    float4 pbr_params;         // x: metallic, y: roughness, z: alpha_cutoff, w: shading_model
    float4 emissive_and_flags; // rgb: emissive, w: outline_mode
    uint4 tex_slots;           // x: albedo, y: palette, z: normal_gl, w: orm (R=AO, G=Rough, B=Met)
    uint4 extra_slots;         // x: detail_a (snow), y: detail_b (red cliff), z: detail_c (forest), w: flags (bit0: double_sided, bit1: alpine_biome)
};

struct GpuDrawInstance {
    float4x4 model;            // camera-relative
    float4x4 prev_model;       // previous frame camera-relative
    float4 tint;               // linear RGBA multiplier
    float4 bounds_sphere;      // xyz: camera-relative world center, w: world bounding radius
    uint64_t vertex_bda;
    uint64_t index_bda;
    uint material_idx;
    uint entity_id_lo;
    uint tags_lo;
    uint skin_offset;          // 0xFFFFFFFF = unskinned
    uint skin_count;
    uint flags;                // bit0: foliage, bit1: water, bit2: outline, bit3: proxy, bit4: cast_shadow, bit5: far_shadow
    uint batch_idx;            // GPU indirect draw batch index
    uint batch_base_instance;  // base slice into visible_indices[]
};

static const uint TAG_OUTLINE       = 1u << 26;
static const uint TAG_VOXEL_FOLIAGE = 1u << 28;
static const uint TAG_EMITTER       = 1u << 31;

static const uint SHADING_PBR     = 0u;
static const uint SHADING_TOON    = 1u;
static const uint SHADING_FOLIAGE = 2u;
static const uint SHADING_WATER   = 3u;
static const uint SHADING_EMITTER = 4u;
static const uint SHADING_TERRAIN = 5u;

float3 srgbToLinear(float3 c) {
    return pow(max(c, 0.0), 2.2);
}

float3 linearToSrgb(float3 c) {
    return pow(max(c, 0.0), 1.0 / 2.2);
}

float3 acesFilmic(float3 x) {
    const float a = 2.51;
    const float b = 0.03;
    const float c = 2.43;
    const float d = 0.59;
    const float e = 0.14;
    return saturate((x * (a * x + b)) / (x * (c * x + d) + e));
}

float3 evalCelestialSky(float3 dir, float3 sunDir, float3 moonDir, float hour, bool isSkyDome) {
    float3 d = normalize(dir);
    float up = saturate(d.y);
    float sunElev = sunDir.y;
    float dayT = smoothstep(-0.12, 0.25, sunElev);
    float twilight = exp(-pow((sunElev - 0.02) / 0.15, 2.0));

    float3 nightZenith = float3(0.015, 0.028, 0.075);
    float3 nightHorizon = float3(0.04, 0.07, 0.14);
    float3 dayZenith = float3(0.10, 0.28, 0.68);
    float3 dayHorizon = float3(0.55, 0.72, 0.92);
    float3 sunsetHorizon = float3(1.05, 0.44, 0.18);

    float3 zenith = lerp(nightZenith, dayZenith, dayT);
    float3 horizon = lerp(nightHorizon, dayHorizon, dayT);
    horizon = lerp(horizon, sunsetHorizon, twilight * 0.75);

    float3 sky = lerp(horizon, zenith, pow(up, 0.55));

    // Mie solar glow & crisp solar disc (disc only on background sky dome, never in horizon fog)
    float sunDot = max(dot(d, normalize(sunDir)), 0.0);
    float sunGlow = pow(sunDot, 10.0) * (0.28 + 0.55 * twilight) + (isSkyDome ? pow(sunDot, 256.0) * 3.5 : 0.0);
    float sunDisc = isSkyDome ? smoothstep(0.9994, 0.99985, sunDot) * 18.0 : 0.0;
    float3 sunCol = lerp(float3(1.0, 0.42, 0.14), float3(1.0, 0.94, 0.82), smoothstep(0.0, 0.35, sunElev));
    sky += sunCol * (sunGlow + sunDisc) * smoothstep(-0.08, 0.06, sunElev);

    // Opposite Moon glow & disc
    float moonDot = max(dot(d, normalize(moonDir)), 0.0);
    float moonVis = smoothstep(-0.04, 0.12, moonDir.y);
    float moonGlow = pow(moonDot, 18.0) * 0.18 + (isSkyDome ? pow(moonDot, 400.0) * 2.5 : 0.0);
    float moonDisc = isSkyDome ? smoothstep(0.9993, 0.99975, moonDot) * 6.0 : 0.0;
    sky += float3(0.62, 0.78, 1.0) * (moonGlow + moonDisc) * moonVis;

    // Subtle procedural starfield at night (background sky dome only, never aerial fog or IBL)
    if (isSkyDome && dayT < 0.55 && d.y > 0.05) {
        float3 cell = floor(d * 220.0);
        float h = frac(sin(dot(cell, float3(12.9898, 78.233, 37.719))) * 43758.5453);
        if (h > 0.9965) {
            float twinkle = 0.65 + 0.35 * sin(hour * 9.0 + h * 100.0);
            sky += float3(0.75, 0.85, 1.0) * ((1.0 - dayT * 1.8) * twinkle * 1.4);
        }
    }
    return sky;
}
