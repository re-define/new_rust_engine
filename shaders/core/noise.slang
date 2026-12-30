#ifndef ENGINE_NOISE_INCLUDED
#define ENGINE_NOISE_INCLUDED

// Shared deterministic procedural 2D/3D hash, value noise, FBM, and Curl Noise helpers.
// Consolidates `material_eval.slang`, `niagara_render.slang`, `niagara_sim.slang`,
// `sky_effects.slang`, and `tessellation.slang`.

// -----------------------------------------------------------------------------
// 1. Integer-grid 2D hash / value noise / FBM (world-space materials & foliage)
// -----------------------------------------------------------------------------
float hash21iMixed(uint qx, uint qy) {
    uint n = (qx ^ qy) * 1597334677u;
    n = (n ^ (n >> 16u)) * 0x45d9f3bu;
    n ^= (n >> 16u);
    return float(n & 0x00FFFFFFu) * (1.0 / 16777216.0);
}

float vnoise2(float2 p) {
    float2 fl = floor(p);
    int2 i = int2(fl);
    float2 f = saturate(p - fl);
    f = f * f * (3.0 - 2.0 * f);
    uint qx0 = uint(i.x) * 1597334677u;
    uint qx1 = qx0 + 1597334677u;
    uint qy0 = uint(i.y) * 3812015801u;
    uint qy1 = qy0 + 3812015801u;
    float a = hash21iMixed(qx0, qy0);
    float b = hash21iMixed(qx1, qy0);
    float c = hash21iMixed(qx0, qy1);
    float d = hash21iMixed(qx1, qy1);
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
// 3. 3D hash, value noise, and analytical Curl Noise (VFX & Tessellation)
// -----------------------------------------------------------------------------
float hash31(float3 p) {
    p = frac(p * 0.1031);
    p += dot(p, p.yzx + 33.33);
    return frac((p.x + p.y) * p.z);
}

/// Smooth 3D value noise in `[0, 1]` and its analytical gradient `out_grad` (24 `hash31` vs 144 for FD curl!).
float noise3WithGrad(float3 x, out float3 out_grad) {
    float3 i = floor(x);
    float3 f = frac(x);
    float3 u = f * f * (3.0 - 2.0 * f);
    float3 du = 6.0 * f * (1.0 - f);
    float n000 = hash31(i + float3(0, 0, 0));
    float n100 = hash31(i + float3(1, 0, 0));
    float n010 = hash31(i + float3(0, 1, 0));
    float n110 = hash31(i + float3(1, 1, 0));
    float n001 = hash31(i + float3(0, 0, 1));
    float n101 = hash31(i + float3(1, 0, 1));
    float n011 = hash31(i + float3(0, 1, 1));
    float n111 = hash31(i + float3(1, 1, 1));

    float k0 = n000;
    float k1 = n100 - n000;
    float k2 = n010 - n000;
    float k3 = n001 - n000;
    float k4 = n000 - n100 - n010 + n110;
    float k5 = n000 - n010 - n001 + n011;
    float k6 = n000 - n100 - n001 + n101;
    float k7 = -n000 + n100 + n010 - n110 + n001 - n101 - n011 + n111;

    out_grad = du * float3(
        k1 + k4 * u.y + k6 * u.z + k7 * u.y * u.z,
        k2 + k5 * u.z + k4 * u.x + k7 * u.z * u.x,
        k3 + k6 * u.x + k5 * u.y + k7 * u.x * u.y
    );
    return k0 + k1 * u.x + k2 * u.y + k3 * u.z
         + k4 * u.x * u.y + k5 * u.y * u.z + k6 * u.z * u.x + k7 * u.x * u.y * u.z;
}

/// Smooth 3D value noise in `[0, 1]` via direct nested 7x trilinear lerp.
float noise3_01(float3 x) {
    float3 i = floor(x);
    float3 f = frac(x);
    float3 u = f * f * (3.0 - 2.0 * f);
    float n000 = hash31(i + float3(0, 0, 0));
    float n100 = hash31(i + float3(1, 0, 0));
    float n010 = hash31(i + float3(0, 1, 0));
    float n110 = hash31(i + float3(1, 1, 0));
    float nxy0 = lerp(lerp(n000, n100, u.x), lerp(n010, n110, u.x), u.y);
    float n001 = hash31(i + float3(0, 0, 1));
    float n101 = hash31(i + float3(1, 0, 1));
    float n011 = hash31(i + float3(0, 1, 1));
    float n111 = hash31(i + float3(1, 1, 1));
    float nxy1 = lerp(lerp(n001, n101, u.x), lerp(n011, n111, u.x), u.y);
    return lerp(nxy0, nxy1, u.z);
}

/// 4-octave 3D FBM in `[0, 1]` (seamless on cylindrical/spherical coordinates!).
float fbm3(float3 p) {
    float v = 0.0;
    float a = 0.5;
    [unroll]
    for (int i = 0; i < 4; ++i) {
        v += a * noise3_01(p);
        p = p * 2.03 + float3(13.7, 29.1, 47.3);
        a *= 0.5;
    }
    return v;
}

/// Exact divergence-free analytical 3D Curl Noise (3 noise+grad evals = 24 hashes vs 144 finite-diff hashes!).
float3 curlNoise3(float3 p) {
    float3 gx, gy, gz;
    noise3WithGrad(p, gx);
    noise3WithGrad(p + float3(19.19, 47.31, 11.73), gy);
    noise3WithGrad(p + float3(73.13, 29.41, 61.17), gz);
    // Scale by 2.0 to match signed `2 * noise3_01 - 1` potential amplitude.
    return 2.0 * float3(gz.y - gy.z, gx.z - gz.x, gy.x - gx.y);
}

#endif
