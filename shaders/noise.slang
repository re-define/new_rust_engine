#ifndef ENGINE_NOISE_INCLUDED
#define ENGINE_NOISE_INCLUDED

// Shared deterministic procedural 2D/3D hash, value noise, FBM, and Curl Noise helpers.
// Consolidates `material_eval.slang`, `niagara_render.slang`, `niagara_sim.slang`,
// `sky_effects.slang`, and `tessellation.slang`.

// -----------------------------------------------------------------------------
// 1. Integer-grid 2D hash / value noise / FBM (world-space materials & foliage)
// -----------------------------------------------------------------------------
float hash21i(int2 p) {
    uint2 q = uint2(p) * uint2(1597334677u, 3812015801u);
    uint n = (q.x ^ q.y) * 1597334677u;
    n = (n ^ (n >> 16u)) * 0x45d9f3bu;
    n ^= (n >> 16u);
    return float(n & 0x00FFFFFFu) * (1.0 / 16777216.0);
}

float vnoise2(float2 p) {
    float2 fl = floor(p);
    int2 i = int2(fl);
    float2 f = saturate(p - fl);
    f = f * f * (3.0 - 2.0 * f);
    float a = hash21i(i);
    float b = hash21i(i + int2(1, 0));
    float c = hash21i(i + int2(0, 1));
    float d = hash21i(i + int2(1, 1));
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}

float fbm2i(float2 p) {
    float v = 0.0;
    float a = 0.5;
    [unroll]
    for (int k = 0; k < 4; ++k) {
        v += a * vnoise2(p);
        p = p * 2.03 + float2(17.1, 31.7);
        a *= 0.5;
    }
    return v;
}

// -----------------------------------------------------------------------------
// 2. Rotated float-grid 2D hash / value noise / FBM (VFX sprites & cumulus sky)
// -----------------------------------------------------------------------------
float hash21(float2 p) {
    p = frac(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return frac(p.x * p.y);
}

float noise2(float2 p) {
    float2 i = floor(p);
    float2 f = frac(p);
    f = f * f * (3.0 - 2.0 * f);
    float a = hash21(i);
    float b = hash21(i + float2(1.0, 0.0));
    float c = hash21(i + float2(0.0, 1.0));
    float d = hash21(i + float2(1.0, 1.0));
    return lerp(lerp(a, b, f.x), lerp(c, d, f.x), f.y);
}

float fbm2(float2 p) {
    float v = 0.0;
    float a = 0.5;
    float2x2 rot = float2x2(0.80, -0.60, 0.60, 0.80);
    [unroll]
    for (int i = 0; i < 4; ++i) {
        v += a * noise2(p);
        p = mul(rot, p) * 2.05 + float2(1.7, 9.2);
        a *= 0.5;
    }
    return v;
}

// -----------------------------------------------------------------------------
// 3. 3D hash, value noise, and finite-difference Curl Noise (VFX & Tessellation)
// -----------------------------------------------------------------------------
float hash31(float3 p) {
    p = frac(p * 0.1031);
    p += dot(p, p.yzx + 33.33);
    return frac((p.x + p.y) * p.z);
}

/// Smooth 3D value noise in `[0, 1]`.
float noise3_01(float3 x) {
    float3 i = floor(x);
    float3 f = frac(x);
    f = f * f * (3.0 - 2.0 * f);
    float n000 = hash31(i + float3(0, 0, 0));
    float n100 = hash31(i + float3(1, 0, 0));
    float n010 = hash31(i + float3(0, 1, 0));
    float n110 = hash31(i + float3(1, 1, 0));
    float n001 = hash31(i + float3(0, 0, 1));
    float n101 = hash31(i + float3(1, 0, 1));
    float n011 = hash31(i + float3(0, 1, 1));
    float n111 = hash31(i + float3(1, 1, 1));
    return lerp(
        lerp(lerp(n000, n100, f.x), lerp(n010, n110, f.x), f.y),
        lerp(lerp(n001, n101, f.x), lerp(n011, n111, f.x), f.y),
        f.z
    );
}

/// Smooth 3D signed value noise in `[-1, 1]`.
float noise3(float3 x) {
    return noise3_01(x) * 2.0 - 1.0;
}

float3 potential3(float3 p) {
    return float3(
        noise3(p),
        noise3(p + float3(19.19, 47.31, 11.73)),
        noise3(p + float3(73.13, 29.41, 61.17))
    );
}

float3 curlNoise3(float3 p) {
    const float e = 0.08;
    float3 dx = (potential3(p + float3(e, 0, 0)) - potential3(p - float3(e, 0, 0))) / (2.0 * e);
    float3 dy = (potential3(p + float3(0, e, 0)) - potential3(p - float3(0, e, 0))) / (2.0 * e);
    float3 dz = (potential3(p + float3(0, 0, e)) - potential3(p - float3(0, 0, e))) / (2.0 * e);
    return float3(dy.z - dz.y, dz.x - dx.z, dx.y - dy.x);
}

#endif
