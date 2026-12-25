// UE6 Niagara Hardware HDR Rasterizer (`vs_sprite`, `fs_sprite`, `vs_ribbon`, `fs_ribbon`)
// Renders alpha-blended smoke & additive HDR sparks/shockwaves/arcane-sigils/slash-crescents/ribbons
// straight into `HdrColor` with `vis64` soft depth-fade, feeding ACES Tonemap + 6-Mip Bloom!
import common;
#include "niagara_common.slang"

struct NiagaraRenderPush {
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint64_t particles_bda;
    uint64_t alive_indices_bda;
    uint64_t ribbons_bda;
    float    time_s;
    uint     ribbon_count;
    uint     pad0;
    uint     pad1;
};

[[vk::push_constant]] ConstantBuffer<NiagaraRenderPush> pc;

// 2D procedural FBM noise for plasma erosion, smoke clouds & shockwave ripples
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
    [unroll] for (int i = 0; i < 4; ++i) {
        v += a * noise2(p);
        p = mul(rot, p) * 2.05 + float2(1.7, 9.2);
        a *= 0.5;
    }
    return v;
}

float sdEquilateralTriangle(float2 p, float r) {
    const float k = 1.7320508;
    p.x = abs(p.x) - r;
    p.y = p.y + r / k;
    if (p.x + k * p.y > 0.0) p = float2(p.x - k * p.y, -k * p.x - p.y) * 0.5;
    p.x -= clamp(p.x, -2.0 * r, 0.0);
    return -length(p) * sign(p.y);
}

float computeSoftDepthFade(GpuCamera cam, float4 svPos, float softFadeM) {
    uint2 size = cam.screen_and_counts.xy;
    int2 px = clamp(int2(svPos.xy), int2(0, 0), int2(size) - 1);
    uint64_t v64 = ((uint64_t*)pc.vis64_bda)[uint(px.y) * size.x + uint(px.x)];
    if (v64 == 0ull) return 1.0;
    float sceneRevZ = asfloat(uint(v64 >> 32ull));
    if (sceneRevZ > svPos.z + 1e-6) return 0.0;
    float sceneZ = cam.cull_limits.w / max(sceneRevZ, 1e-7);
    float fragZ  = cam.cull_limits.w / max(svPos.z, 1e-7);
    float deltaZ = max(sceneZ - fragZ, 0.0);
    return saturate(deltaZ / max(softFadeM, 0.02));
}

// =============================================================================
// 1. GPU Sprites (Billboards, Velocity Sparks, Ground Rings, Arcane Sigils, Slash Crescents, Smoke)
// =============================================================================
struct SpriteVertOut {
    float4 pos       : SV_Position;
    float2 uv        : TEXCOORD0;
    float4 color     : TEXCOORD1;
    float4 misc      : TEXCOORD2; // x=normAge, y=softFade, z=innerRatio, w=uvScroll
    nointerpolation uint4 meta : TEXCOORD3; // x=shape, y=blend, z=seed, w=asuint(emissiveBoost)
};

[shader("vertex")]
SpriteVertOut vs_sprite(uint vid : SV_VertexID, uint iid : SV_InstanceID) {
    SpriteVertOut o = (SpriteVertOut)0;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint pIdx = ((uint*)pc.alive_indices_bda)[iid];
    GpuVfxParticle p = ((GpuVfxParticle*)pc.particles_bda)[pIdx];

    float normAge = saturate(p.pos_age.w / max(p.vel_life.w, 0.01));
    float size = p.size_rot.x * sampleSizeCurve4(p.size_stops, normAge);
    float4 col = sampleColorCurve4(p.color_01, p.color_23, normAge);

    uint flags = p.flags_seed.x;
    uint shape = flags & 0xFFu;
    uint blend = (flags >> 8u) & 0xFu;
    uint align = (flags >> 12u) & 0xFu;
    bool isLocal = (flags & VFX_FLAG_LOCAL_SPACE) != 0u;
    float3 worldCenter = isLocal
        ? (p.vortex_origin.xyz + quatRotate(p.orient_quat, p.pos_age.xyz))
        : p.pos_age.xyz;
    float3 worldVel = isLocal
        ? quatRotate(p.orient_quat, p.vel_life.xyz)
        : p.vel_life.xyz;

    // 2 triangles per quad: 0,1,2 and 2,1,3
    static const float2 kCorners[6] = {
        float2(-1.0, -1.0), float2( 1.0, -1.0), float2(-1.0,  1.0),
        float2(-1.0,  1.0), float2( 1.0, -1.0), float2( 1.0,  1.0)
    };
    float2 corner = kCorners[vid % 6u];
    float2 uv = corner * 0.5 + 0.5;

    float3 camRight = float3(cam.view[0][0], cam.view[0][1], cam.view[0][2]);
    float3 camUp    = float3(cam.view[1][0], cam.view[1][1], cam.view[1][2]);

    float3 rightAxis = camRight;
    float3 upAxis    = camUp;
    float halfW = size * 0.5;
    float halfH = size * 0.5;

    if (align == VFX_ALIGN_VELOCITY) {
        float speed = length(worldVel);
        float3 vDir = speed > 0.05 ? (worldVel / speed) : camUp;
        float3 toCam = normalize(-worldCenter + float3(0, 1e-4, 0));
        float3 side = cross(vDir, toCam);
        if (length(side) < 1e-4) side = camRight;
        rightAxis = normalize(side);
        upAxis = vDir;
        halfH = size * 0.5 + speed * p.size_rot.w;
    } else if (align == VFX_ALIGN_GROUND) {
        float c = cos(p.size_rot.y);
        float s = sin(p.size_rot.y);
        rightAxis = float3(c, 0.0, s);
        upAxis    = float3(-s, 0.0, c);
    } else if (align == VFX_ALIGN_AXIS_Y) {
        float3 toCam = normalize(float3(-worldCenter.x, 0.0, -worldCenter.z) + float3(1e-4, 0, 0));
        rightAxis = normalize(cross(float3(0, 1, 0), toCam));
        upAxis    = float3(0, 1, 0);
        halfH     = size * 0.5 * max(1.0, p.size_rot.w);
    } else if (align == VFX_ALIGN_EMITTER) {
        // Horizontal sweeping slash crescent plane tilted slightly along emitter orientation
        rightAxis = normalize(quatRotate(p.orient_quat, float3(1.0, 0.18, 0.0)));
        upAxis    = normalize(quatRotate(p.orient_quat, float3(0.0, 0.0, 1.0)));
        halfW     = size * 0.65;
        halfH     = size * 0.50;
    } else {
        // Camera-facing with particle roll
        float c = cos(p.size_rot.y);
        float s = sin(p.size_rot.y);
        rightAxis = camRight * c - camUp * s;
        upAxis    = camRight * s + camUp * c;
    }

    float3 worldPos = worldCenter + rightAxis * (corner.x * halfW) + upAxis * (corner.y * halfH);
    o.pos   = mul(cam.view_proj, float4(worldPos, 1.0));
    o.uv    = uv;
    o.color = col;
    o.misc  = float4(normAge, p.render_misc.y, p.render_misc.z, p.render_misc.w);
    o.meta  = uint4(shape, blend, p.flags_seed.y, p.flags_seed.w);
    return o;
}

[shader("fragment")]
float4 fs_sprite(SpriteVertOut inp) : SV_Target0 {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float depthFade = computeSoftDepthFade(cam, inp.pos, inp.misc.y);
    if (depthFade <= 1e-4) discard;

    uint shape = inp.meta.x;
    uint blend = inp.meta.y;
    float seedF = float(inp.meta.z & 1023u) * 0.037;
    float emissiveBoost = asfloat(inp.meta.w);
    float normAge = inp.misc.x;
    float innerRatio = inp.misc.z;
    float uvScroll = inp.misc.w;

    float2 p = inp.uv * 2.0 - 1.0;
    float r = length(p);

    float mask = 0.0;
    float coreHot = 0.0;

    if (shape == VFX_SHAPE_SOFT_GLOW) {
        if (r >= 1.0) discard;
        float halo = pow(saturate(1.0 - r), 2.2);
        float core = exp(-r * r * 11.0);
        float shimmer = 0.85 + 0.15 * fbm2(p * 3.0 + float2(seedF, -pc.time_s * uvScroll));
        mask = (halo * 0.65 + core * 1.15) * shimmer;
        coreHot = core;
    } else if (shape == VFX_SHAPE_SPARK_NEEDLE) {
        // Razor-sharp elongated glowing spark needle along +Y
        float d = length(float2(p.x * 3.4, p.y));
        if (d >= 1.0) discard;
        float core = exp(-(p.x * p.x * 38.0 + p.y * p.y * 5.5));
        float halo = pow(saturate(1.0 - d), 2.5);
        mask = halo * 0.48 + core * 1.45;
        coreHot = core;
    } else if (shape == VFX_SHAPE_SHOCKWAVE_RING) {
        if (r >= 1.0) discard;
        float ang = atan2(p.y, p.x);
        float n = fbm2(float2(ang * 2.5 + seedF, r * 6.0 - pc.time_s * uvScroll));
        float outerEdge = smoothstep(1.0, 0.88, r);
        float innerEdge = smoothstep(innerRatio - 0.18 + n * 0.14, 0.90, r);
        float crest = exp(-pow((r - 0.90) / 0.055, 2.0));
        mask = outerEdge * (innerEdge * (0.55 + 0.65 * n) + crest * 1.35);
        coreHot = crest;
    } else if (shape == VFX_SHAPE_ARCANE_SIGIL) {
        if (r >= 1.0) discard;
        float ang = atan2(p.y, p.x);
        // Outer double concentric rings
        float ring1 = exp(-pow((r - 0.92) / 0.022, 2.0));
        float ring2 = exp(-pow((r - 0.78) / 0.018, 2.0));
        float ring3 = exp(-pow((r - 0.44) / 0.016, 2.0));
        // 12-fold angular arcane glyph ticks between ring1 & ring2
        float sector = abs(sin(ang * 12.0));
        float glyphs = smoothstep(0.75, 0.96, sector) * smoothstep(0.78, 0.81, r) * smoothstep(0.92, 0.89, r);
        // Inscribed hexagram (two counter-oriented equilateral triangles)
        float dTriA = abs(sdEquilateralTriangle(p, 0.72));
        float dTriB = abs(sdEquilateralTriangle(float2(p.x, -p.y), 0.72));
        float hexagram = exp(-pow(min(dTriA, dTriB) / 0.022, 2.0)) * step(r, 0.79);
        // Inner animated energy pulse + radial spokes
        float spokes = smoothstep(0.92, 0.99, abs(sin(ang * 6.0))) * smoothstep(0.18, 0.25, r) * smoothstep(0.78, 0.74, r);
        float pulse = 0.72 + 0.28 * sin(pc.time_s * 7.0 - r * 12.0);
        float centerCore = exp(-r * r * 28.0);
        float sigil = (ring1 * 1.2 + ring2 * 1.0 + ring3 * 0.9 + glyphs * 1.1 + hexagram * 1.25 + spokes * 0.55 + centerCore * 1.3) * pulse;
        // Soft ground aura bed
        float bed = exp(-r * r * 3.0) * 0.16;
        mask = sigil + bed;
        coreHot = saturate(ring1 + hexagram * 0.7 + centerCore);
    } else if (shape == VFX_SHAPE_SMOKE_PUFF) {
        if (r >= 1.0) discard;
        float n = fbm2(p * 2.2 + float2(seedF + normAge * 0.4, seedF * 1.7 - normAge * 0.3));
        float density = smoothstep(0.98, 0.22, r + (n - 0.5) * 0.45);
        // Soft top-rim shading for volumetric smoke depth
        float lit = 0.65 + 0.35 * saturate(0.5 - p.y * 0.5 + (n - 0.4) * 0.6);
        float alpha = saturate(density * inp.color.a * depthFade);
        if (alpha <= 1e-3) discard;
        return float4(inp.color.rgb * lit, alpha);
    } else if (shape == VFX_SHAPE_SLASH_CRESCENT) {
        // Sweeping razor-sharp crescent blade wave moving toward +Y in quad UV
        float dOuter = length(p - float2(0.0, -0.15));
        float dInner = length(p - float2(0.0, -0.46));
        float crescent = smoothstep(0.96, 0.80, dOuter) * smoothstep(0.68, 0.86, dInner);
        float tipTaper = smoothstep(-0.35, 0.25, p.y);
        float n = fbm2(float2(p.x * 4.5 + seedF, p.y * 5.0 - pc.time_s * 6.0));
        float edgeCore = exp(-pow((dOuter - 0.84) / 0.055, 2.0)) * tipTaper * smoothstep(0.68, 0.82, dInner);
        mask = crescent * tipTaper * (0.55 + 0.75 * n) + edgeCore * 1.8;
        coreHot = edgeCore;
    } else if (shape == VFX_SHAPE_STAR_FLARE) {
        if (r >= 1.0) discard;
        float horiz = exp(-abs(p.y) * 18.0) * exp(-abs(p.x) * 2.4);
        float vert  = exp(-abs(p.x) * 18.0) * exp(-abs(p.y) * 3.8);
        float core  = exp(-r * r * 14.0);
        float halo  = pow(saturate(1.0 - r), 3.0) * 0.45;
        mask = horiz * 1.3 + vert * 0.85 + core * 1.7 + halo;
        coreHot = saturate(core + horiz * 0.6);
    }

    float intensity = mask * inp.color.a * depthFade;
    if (intensity <= 1e-4) discard;

    if (blend == VFX_BLEND_ALPHA) {
        return float4(inp.color.rgb, saturate(intensity));
    }
    // Additive HDR emission with restrained incandescent core so rich chromatic hue survives ACES
    float3 hdr = (inp.color.rgb + float3(coreHot * 0.24) * max(inp.color.r, max(inp.color.g, inp.color.b)))
               * intensity * emissiveBoost;
    return float4(max(hdr, 0.0), 1.0);
}

// =============================================================================
// 2. GPU Ribbons (Dual-Edge Catmull-Rom Blade Slash Arcs & Crackling Lightning Bolts)
// =============================================================================
struct RibbonVertOut {
    float4 pos    : SV_Position;
    float2 uv     : TEXCOORD0; // x = u (0 head -> 1 tail), y = v (0 hilt/left -> 1 tip/right)
    float4 color  : TEXCOORD1;
    float4 params : TEXCOORD2; // x=style, y=softFade, z=coreBoost, w=time_s
    float2 extra  : TEXCOORD3; // x=erosion, y=uvScroll
};

[shader("vertex")]
RibbonVertOut vs_ribbon(uint vid : SV_VertexID, uint iid : SV_InstanceID) {
    RibbonVertOut o = (RibbonVertOut)0;
    if (iid >= pc.ribbon_count) return o;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVfxRibbonQuad q = ((GpuVfxRibbonQuad*)pc.ribbons_bda)[iid];

    // Quad vertices: 0=(p0: u0,v0), 1=(p1: u0,v1), 2=(p2: u1,v0), 3=(p3: u1,v1)
    static const uint kIdx[6] = { 0u, 1u, 2u, 2u, 1u, 3u };
    uint c = kIdx[vid % 6u];

    float3 wp;
    float2 uv;
    float4 col;
    if (c == 0u)      { wp = q.p0_u0.xyz;      uv = float2(q.p0_u0.w, 0.0); col = q.color0; }
    else if (c == 1u) { wp = q.p1_u1.xyz;      uv = float2(q.p0_u0.w, 1.0); col = q.color0; }
    else if (c == 2u) { wp = q.p2_erosion.xyz; uv = float2(q.p1_u1.w, 0.0); col = q.color1; }
    else              { wp = q.p3_scroll.xyz;  uv = float2(q.p1_u1.w, 1.0); col = q.color1; }

    o.pos    = mul(cam.view_proj, float4(wp, 1.0));
    o.uv     = uv;
    o.color  = col;
    o.params = q.params;
    o.extra  = float2(q.p2_erosion.w, q.p3_scroll.w);
    return o;
}

[shader("fragment")]
float4 fs_ribbon(RibbonVertOut inp) : SV_Target0 {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float depthFade = computeSoftDepthFade(cam, inp.pos, inp.params.y);
    if (depthFade <= 1e-4) discard;

    uint style = uint(inp.params.x + 0.5);
    float coreBoost = inp.params.z;
    float timeS = inp.params.w;
    float erosion = inp.extra.x;
    float uvScroll = inp.extra.y;
    float u = inp.uv.x; // 0 = blade leading edge, 1 = fading tail
    float v = inp.uv.y; // 0 = hilt/left, 1 = blade tip/right

    if (style == VFX_RIBBON_LIGHTNING) {
        // Blazing electric filament core + pulsing outer plasma corona
        float dist = abs(v - 0.5) * 2.0;
        float core = exp(-dist * dist * 24.0);
        float corona = pow(saturate(1.0 - dist), 2.2);
        float crackle = 0.72 + 0.28 * fbm2(float2(u * 12.0 - timeS * uvScroll, v * 4.0));
        float endFade = smoothstep(0.0, 0.05, u) * smoothstep(1.0, 0.95, u);
        float energy = (core * coreBoost + corona * 0.85) * crackle * endFade * depthFade;
        float3 col = inp.color.rgb * energy + float3(core * coreBoost * 0.65) * max(inp.color.r, max(inp.color.g, inp.color.b)) * endFade * depthFade;
        if (energy <= 1e-4) discard;
        return float4(max(col, 0.0), 1.0);
    }

    if (style == VFX_RIBBON_SMOKE) {
        float edge = sin(saturate(v) * 3.14159265);
        float n = fbm2(float2(u * 4.5 - timeS * uvScroll, v * 3.0));
        float tailFade = pow(saturate(1.0 - u), 1.4) * smoothstep(0.0, 0.06, u);
        float density = saturate(edge * (0.45 + 0.75 * n) * tailFade * inp.color.a * depthFade);
        if (density <= 1e-3) discard;
        return float4(max(inp.color.rgb * density, 0.0), density);
    }

    // BladeSlash / EnergyBeam: razor-sharp cutting edge along blade tip (v -> 1), tapering wispy plasma tail (u -> 1)
    float headFade = smoothstep(0.0, 0.05, u);
    float tailFade = pow(saturate(1.0 - u), 1.55);
    float n = fbm2(float2(u * 5.5 - timeS * uvScroll, v * 3.5));
    float streaks = fbm2(float2(u * 11.0 - timeS * uvScroll * 1.6, v * 9.0));

    // Eroding mask dissolves the tail organically along flame/plasma wisps
    float dissolve = smoothstep(u * erosion, u * erosion + 0.30, n * 0.72 + 0.30 * (1.0 - u));
    // Taper inner blade edge gracefully toward the tip as the trail ages (curved katana slash profile)
    float innerStart = lerp(0.14, 0.62, u);
    float widthMask = smoothstep(innerStart, innerStart + 0.32, v) * smoothstep(1.0, 0.93, v);
    // Razor-thin hot leading cutting edge along blade tip (v ≈ 0.91..0.97)
    float tipEdge = exp(-pow((v - 0.92) / 0.055, 2.0)) * smoothstep(1.0, 0.96, v);

    float body = widthMask * (0.35 + 0.75 * streaks) * dissolve * tailFade * headFade;
    float hotCore = tipEdge * pow(saturate(1.0 - u), 1.05) * headFade * coreBoost;
    float energy = (body + hotCore) * inp.color.a * depthFade;
    if (energy <= 1e-4) discard;

    float peakC = max(inp.color.r, max(inp.color.g, inp.color.b));
    float3 hdr = inp.color.rgb * (body * 0.85 + hotCore * 0.55) * inp.color.a * depthFade
               + float3(0.98, 0.94, 0.86) * (hotCore * 0.22 * peakC * inp.color.a * depthFade);
    return float4(max(hdr, 0.0), 1.0);
}
