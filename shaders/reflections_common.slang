#ifndef REFLECTIONS_COMMON_INCLUDED
#define REFLECTIONS_COMMON_INCLUDED

#include "sampling/dispatch_queue.slang"

struct ReflectionPush {
    uint64_t camera, visibility, environment, signal;
    uint64_t tlas, bindings, skySh, cache, directional;
    uint64_t previous, current;
    uint64_t work, hits;
    uint lighting, gbuf, luts, temporal;
    uint output_motion, width_height;
};
[[vk::push_constant]] ConstantBuffer<ReflectionPush> pc;

uint reflWidth()  { return pc.width_height & 0xffffu; }
uint reflHeight() { return pc.width_height >> 16; }
uint reflNormal() { return pc.gbuf >> 16; }
uint reflAlbedo() { return pc.gbuf & 0xffffu; }
uint reflSky()    { return pc.luts >> 16; }
uint reflBrdf()   { return pc.luts & 0xffffu; }
uint reflMotion() { return pc.output_motion >> 16; }
uint reflOutput() { return pc.output_motion & 0xffffu; }

struct ReflPendingHit {
    uint pixelIdx;
    float rayT;
    uint instance;
    uint cluster;
    uint primitive;
    uint packedMeta; // bit 0: front, bits 1..3: ssrSource, bit 4: glossy, bits 16..31: ssrConf unorm16
    float2 bary;
    float3 traceDir;
    float diameter;
    float3 objRow0;
    uint ssrLightPacked;
    float3 objRow1;
    float ssrDist;
    float3 objRow2;
    float proposalWeight;
};

ReflPendingHit* reflPendingHits() {
    static_assert(sizeof(ReflPendingHit) == STRIDE_REFL_PENDING_HIT,
        "ReflPendingHit stride differs from host allocation");
    return (ReflPendingHit*)(pc.hits + 16);
}

struct ReflSurface {
    float3 p, n, dir, base;
    float rough, width, coat, coatRough, energy;
};

bool loadReflSurface(GpuCamera cam, uint2 pixel, out ReflSurface s) {
    s = (ReflSurface)0;
    float3 color;
    float alpha, metal;
    uint shading;
    bool sggx;
    if (!unpackGbufNormal(gTextures[reflNormal()].Load(int3(pixel, 0)), s.n, s.rough, sggx, alpha) || sggx)
        return false;
    Lobes l = pixelLobes(cam, pixel);
    s.width = l.coat > 0 ? min(s.rough, l.coatRough) : s.rough;
    if (s.width >= 0.47) return false;
    unpackGbufAlbedo(gTextures[reflAlbedo()].Load(int3(pixel, 0)), color, shading, metal);
    if (shading != SHADING_PBR && shading != SHADING_WATER && shading != SHADING_TERRAIN) return false;
    if (!reconstructWorldPosFromVis64(cam, pc.visibility, pixel, cam.screen_and_counts.xy, s.p)) return false;
    float3 view = normalize(-s.p);
    float nv = dot(s.n, view);
    if (nv < 0.015) return false;
    s.dir = reflect(-view, s.n);
    float t = coatTransmission(l, nv);
    uint brdfSlot = reflBrdf();
    s.base = layerSpecular(l, color, metal, nv, s.rough, brdfSlot) * (t * t * traceWeight(s.rough));
    s.coat = 0;
    s.coatRough = l.coatRough;
    if (l.coat > 0) {
        float2 f = gTextures[brdfSlot].SampleLevel(gSamplers[3], float2(nv, l.coatRough), 0).rg;
        s.coat = (0.04 * f.x + f.y) * l.coat * traceWeight(l.coatRough);
    }
    s.energy = s.coat + max(s.base.r, max(s.base.g, s.base.b));
    return s.energy >= 0.001;
}

struct SpecularHit {
    float3 light;
    float distance, confidence;
    uint source;
};

uint2 packReflResult(uint2 pixel, uint index, ReflSurface s, SpecularHit hit) {
    if (hit.confidence < 0.002) return 0;
    float3 old = unpackRadiance(((uint*)pc.environment)[index]);
    float occlusion = gTextures[pc.lighting].Load(int3(pixel, 0)).a;
    // Replace each lobe in proportion to its own roughness. Rough substrates
    // under glossy clearcoat retain their broad environment response.
    uint skySlot = reflSky();
    float3 sky = sampleSkyPrefilter(skySlot, s.dir, s.rough) * s.base;
    if (s.coat > 0) sky += sampleSkyPrefilter(skySlot, s.dir, s.coatRough) * s.coat;
    float3 delta = (hit.light * (s.base + s.coat) - sky) * occlusion;
    float3 specular = max(old + delta, 0);
    // Distance in 1/64 m, confidence, source and perceptual roughness.
    uint metadata = uint(round(hit.distance * 64))
        | (uint(round(saturate(hit.confidence) * 255)) << 16)
        | (hit.source << 24)
        | (uint(round(s.width * 63)) << 26);
    return uint2(packRadiance(specular), metadata);
}

float reflFarWeight(float rough, float energy, float originW) {
    return (1 - smoothstep(0.25, 0.36, rough))
        * smoothstep(0.012, 0.045, energy)
        * (1 - smoothstep(52.0, 82.0, originW));
}

float reflExtent(float rough) {
    return lerp(94.0, 18.0, saturate(rough * rough * 4.0));
}

#endif
