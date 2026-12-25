// Shared GPU ABI structs & math helpers for UE6 Niagara-modeled GPU VFX system
#ifndef NIAGARA_COMMON_INCLUDED
#define NIAGARA_COMMON_INCLUDED

static const uint VFX_MAX_PARTICLES = 65536u;

static const uint VFX_SHAPE_SOFT_GLOW      = 0u;
static const uint VFX_SHAPE_SPARK_NEEDLE   = 1u;
static const uint VFX_SHAPE_SHOCKWAVE_RING = 2u;
static const uint VFX_SHAPE_ARCANE_SIGIL   = 3u;
static const uint VFX_SHAPE_SMOKE_PUFF     = 4u;
static const uint VFX_SHAPE_SLASH_CRESCENT = 5u;
static const uint VFX_SHAPE_STAR_FLARE     = 6u;

static const uint VFX_BLEND_ADDITIVE = 0u;
static const uint VFX_BLEND_ALPHA    = 1u;

static const uint VFX_ALIGN_CAMERA   = 0u;
static const uint VFX_ALIGN_VELOCITY = 1u;
static const uint VFX_ALIGN_GROUND   = 2u;
static const uint VFX_ALIGN_AXIS_Y   = 3u;
static const uint VFX_ALIGN_EMITTER  = 4u;

static const uint VFX_RIBBON_BLADE     = 0u;
static const uint VFX_RIBBON_LIGHTNING = 1u;
static const uint VFX_RIBBON_BEAM      = 2u;
static const uint VFX_RIBBON_SMOKE     = 3u;

static const uint VFX_ALPHA_DEPTH_BUCKETS = 256u;
static const uint VFX_FLAG_GROUND_BOUNCE  = 1u << 16u;
static const uint VFX_FLAG_LOCAL_SPACE    = 1u << 17u;
static const uint VFX_FLAG_STATELESS      = 1u << 18u;

// 208-byte self-contained persistent GPU particle (matches `engine_vfx::GpuVfxParticle`)
struct GpuVfxParticle {
    float4 pos_age;          // xyz = cam-rel pos, w = age (<0 dead)
    float4 vel_life;         // xyz = vel (m/s), w = lifetime
    float4 size_rot;         // x = base_size, y = angle, z = ang_vel, w = vel_stretch
    float4 size_stops;       // 4-stop size multiplier curve
    uint4  color_01;         // packed half4 stops 0 and 1
    uint4  color_23;         // packed half4 stops 2 and 3
    float4 gravity_drag;     // xyz = gravity, w = drag
    float4 curl_ground;      // x = curl_str, y = curl_freq, z = curl_speed, w = ground_y_rel
    float4 vortex_origin;    // xyz = emitter origin (cam-rel), w = vortex_strength (around Y)
    float4 attractor_params; // xyz = attractor pos (cam-rel), w = attractor_strength
    float4 orient_quat;      // emitter quaternion (xyzw)
    float4 render_misc;      // x = restitution, y = soft_fade_m, z = ring_inner_ratio, w = uv_scroll
    uint4  flags_seed;       // x = packed shape|blend|align|ground, y = seed, z = asuint(vortex_pull_in), w = asuint(emissive_boost)
};

// 256-byte GPU emitter runtime descriptor (matches `engine_vfx::GpuVfxEmitterDesc`)
struct GpuVfxEmitterDesc {
    float4 origin_scale;
    float4 rotation;
    float4 gravity_drag;
    float4 curl_ground;
    float4 vortex_axis_strength;
    float4 attractor_pos_strength;
    float4 bounce_render;
    uint4  render_flags;
    float4 color_stops[4];
    float4 size_stops;
    float4 extra;
    float4 pad0;
    float4 pad1;
};

// 112-byte GPU spawn batch command (matches `engine_vfx::GpuVfxSpawnBatch`)
struct GpuVfxSpawnBatch {
    uint4  header;         // x=emitter_idx, y=count, z=shape_kind, w=vel_kind
    float4 shape_a;
    float4 shape_b;
    float4 vel_dir_spread;
    float4 speed_life;
    float4 size_rot;
    float4 tint_seed;
};

// 112-byte GPU ribbon quad segment (matches `engine_vfx::GpuVfxRibbonQuad`)
struct GpuVfxRibbonQuad {
    float4 p0_u0;
    float4 p1_u1;
    float4 p2_erosion;
    float4 p3_scroll;
    float4 color0;
    float4 color1;
    float4 params; // x=style, y=soft_fade_m, z=core_boost, w=time_s
};

// Standard Vulkan VkDrawIndirectCommand (16 bytes)
struct VfxDrawIndirectCmd {
    uint vertex_count;
    uint instance_count;
    uint first_vertex;
    uint first_instance;
};

// Persistent Niagara state header (64 bytes):
// [0] = ring_cursor, [4..7] = draw_alpha, [8..11] = draw_additive, [12..15] = alpha_scatter_dispatch
struct VfxStateHeader {
    uint ring_cursor;
    uint pad0;
    uint pad1;
    uint pad2;
    VfxDrawIndirectCmd draw_alpha;
    VfxDrawIndirectCmd draw_additive;
    uint alpha_scatter_dispatch[4];
};

// 256-bucket back-to-front logarithmic depth counting sort scratch (2048 bytes)
struct VfxAlphaBuckets {
    uint counts[VFX_ALPHA_DEPTH_BUCKETS];
    uint offsets[VFX_ALPHA_DEPTH_BUCKETS];
};

uint2 packHalf4(float4 c) {
    float4 clamped = clamp(c, float4(-65000.0), float4(65000.0));
    uint r = f32tof16(clamped.x);
    uint g = f32tof16(clamped.y);
    uint b = f32tof16(clamped.z);
    uint a = f32tof16(clamped.w);
    return uint2((r & 0xFFFFu) | (g << 16u), (b & 0xFFFFu) | (a << 16u));
}

float4 unpackHalf4(uint2 p) {
    return float4(
        f16tof32(p.x & 0xFFFFu),
        f16tof32(p.x >> 16u),
        f16tof32(p.y & 0xFFFFu),
        f16tof32(p.y >> 16u)
    );
}

float4 sampleColorCurve4(uint4 c01, uint4 c23, float u) {
    float t = saturate(u) * 3.0;
    uint idx = min(uint(floor(t)), 2u);
    float f = frac(t);
    if (u >= 1.0) { idx = 2u; f = 1.0; }
    float4 s[4] = {
        unpackHalf4(c01.xy),
        unpackHalf4(c01.zw),
        unpackHalf4(c23.xy),
        unpackHalf4(c23.zw)
    };
    return lerp(s[idx], s[idx + 1u], f);
}

float sampleSizeCurve4(float4 s, float u) {
    float t = saturate(u) * 3.0;
    uint idx = min(uint(floor(t)), 2u);
    float f = frac(t);
    if (u >= 1.0) { idx = 2u; f = 1.0; }
    float a = (idx == 0u) ? s.x : ((idx == 1u) ? s.y : s.z);
    float b = (idx == 0u) ? s.y : ((idx == 1u) ? s.z : s.w);
    return lerp(a, b, f);
}

uint vfxHash(uint x) {
    x ^= x >> 16u;
    x *= 0x7feb352du;
    x ^= x >> 15u;
    x *= 0x846ca68bu;
    x ^= x >> 16u;
    return x;
}

float vfxRand01(inout uint s) {
    s = vfxHash(s + 0x9e3779b9u);
    return float(s & 0x00FFFFFFu) * (1.0 / 16777216.0);
}

float3 quatRotate(float4 q, float3 v) {
    float3 t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

#endif
