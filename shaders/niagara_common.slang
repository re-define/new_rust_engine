// Shared GPU ABI structs & math helpers for UE6 Niagara-modeled GPU VFX system
#ifndef NIAGARA_COMMON_INCLUDED
#define NIAGARA_COMMON_INCLUDED

static const uint VFX_MAX_PARTICLES       = 65536u;
static const uint VFX_PERSISTENT_EMITTERS = 1024u;
static const uint VFX_EMITTER_SLOT_MASK   = VFX_PERSISTENT_EMITTERS - 1u;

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

// 64-byte cache-line-aligned persistent GPU particle (matches `engine_vfx::GpuVfxParticle`)
// Immutable forces & curves live in persistent `emitter_table[meta.x & 1023]`.
struct GpuVfxParticle {
    float4 pos_age;   // xyz = cam-rel world pos (or emitter-local pos), w = age (<0 dead)
    float4 vel_life;  // xyz = vel (m/s), w = lifetime
    float4 size_rot;  // x = base_size, y = angle, z = ang_vel, w = reserved
    uint4  meta;      // x = emitter_slot (0..1023) | (flags << 16), y = seed, z = packHalf2(tint.rg), w = packHalf2(tint.b, 1)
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
    float4 pad0; // pad0.x bits = persistent emitter_slot (0..1023)
    float4 pad1;
};

// 112-byte GPU spawn batch command (matches `engine_vfx::GpuVfxSpawnBatch`)
struct GpuVfxSpawnBatch {
    uint4  header;         // x=persistent emitter_slot, y=count, z=shape_kind, w=vel_kind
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

// Persistent Niagara state header (80 bytes; buffer allocated as 128 B):
// [0..15]  = ring_cursor, alive_in_count, alive_out_count, pad0
// [16..31] = draw_alpha (VkDrawIndirectCommand)
// [32..47] = draw_additive (VkDrawIndirectCommand)
// [48..63] = alpha_scatter_dispatch (VkDispatchIndirectCommand + pad)
// [64..79] = sim_dispatch (VkDispatchIndirectCommand + pad)
struct VfxStateHeader {
    uint ring_cursor;
    uint alive_in_count;
    uint alive_out_count;
    uint pad0;
    VfxDrawIndirectCmd draw_alpha;
    VfxDrawIndirectCmd draw_additive;
    uint alpha_scatter_dispatch[4];
    uint sim_dispatch[4];
};

// 256-bucket back-to-front logarithmic depth counting sort scratch (2048 bytes)
struct VfxAlphaBuckets {
    uint counts[VFX_ALPHA_DEPTH_BUCKETS];
    uint offsets[VFX_ALPHA_DEPTH_BUCKETS];
};

uint packHalf2(float2 v) {
    float2 c = clamp(v, float2(-65000.0), float2(65000.0));
    return (f32tof16(c.x) & 0xFFFFu) | (f32tof16(c.y) << 16u);
}

float2 unpackHalf2(uint p) {
    return float2(f16tof32(p & 0xFFFFu), f16tof32(p >> 16u));
}

float4 sampleEmitterColorCurve4(float4 stops[4], float3 tint, float u) {
    float t = saturate(u) * 3.0;
    uint idx = min(uint(floor(t)), 2u);
    float f = frac(t);
    if (u >= 1.0) { idx = 2u; f = 1.0; }
    float4 col = lerp(stops[idx], stops[idx + 1u], f);
    return float4(col.rgb * tint, col.a);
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
