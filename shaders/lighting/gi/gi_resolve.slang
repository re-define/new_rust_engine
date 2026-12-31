// Final gather uses the same receiver-plane metric and four columns as the
// placement passes. Jitter is allowed to move the lookup, never the surface.

groupshared float4 sResolveProbePosDepth[25];
groupshared uint2 sResolveAdaptiveSpan[25];
groupshared uint sResolveCounters[8];
groupshared uint sResolveHistoryValid;

static const uint GI_RESOLVE_FB_SLOTS[8] = {
    FB_GI_PIXELS, FB_GI_GAPS, FB_GI_SURFACE_RESCUE, FB_GI_HISTORY_RESCUE,
    FB_GI_PIXEL_VALID, FB_GI_PIXEL_REUSE, FB_GI_PIXEL_MOVING, FB_GI_PIXEL_LIMITED
};

float probePrimaryWeight(float3 pos, float3 n, float depth, float invDepth,
                         float invFoliageDepth, bool foliage, float4 candPosDepth) {
    if (candPosDepth.w <= 0.0) return 0.0;
    float err = dot(candPosDepth.xyz - pos, n) * invDepth;
    float exponent = (foliage ? -2500.0 : -10000.0) * (err * err);
    if (foliage) {
        float relZ = (candPosDepth.w - depth) * invFoliageDepth;
        exponent += -1200.0 * (relZ * relZ);
    }
    return exp2(exponent);
}

float probeFallbackWeight(float3 pos, float3 n, float depth, float invDepth,
                          float invFoliageDepth, bool foliage, float4 candPosDepth) {
    if (candPosDepth.w <= 0.0) return 0.0;
    float err = dot(candPosDepth.xyz - pos, n) * invDepth;
    float exponent = -1000.0 * (err * err);
    if (foliage) {
        float relZ = (candPosDepth.w - depth) * invFoliageDepth;
        exponent += -1200.0 * (relZ * relZ);
    }
    return exp2(exponent);
}

float2 jitteredLookup(GpuCamera cam, uint2 px, float3 pos, float3 n,
                      float depth, float invDepth, float2 blue2) {
    uint2 size = cam.screen_and_counts.xy;
    float amplitude = PROBE_SPACING * lerp(1.0, 0.5, saturate((depth - 5.0) / 5.0));
    float2 jitter = blue2 * 2.0 - 1.0;
    float2 xy = clamp(float2(px) + jitter * amplitude, 0.0, float2(size - 1u));
    float3 point;
    // Exact equivalence to `exp2(-1000000 * err2) > 0.01`: `err2 < log2(100) / 1000000`.
    if (reconstructWorldPosFromVis64(cam, pc.vis, uint2(xy), size, point)) {
        float err = dot(point - pos, n) * invDepth;
        if (err * err < 6.64385619e-6) return xy;
    }
    return float2(px);
}

bool gatherProbeFootprint(GpuCamera cam, uint2 px, int2 tileOrigin, uint2 grid,
                          float3 pos, float3 n, float depth, bool foliage, float2 blue2,
                          out uint4 slots, out float4 weights) {
    uint2 size = cam.screen_and_counts.xy;
    uint frame = cam.screen_and_counts.w;
    float invDepth = rcp(max(depth, 1.e-5));
    float invFoliageDepth = foliage ? rcp(max(depth, 1.0)) : 0.0;
    // Curled foliage has no coherent 16px tangent plane; skip lookup jitter.
    float2 xy = foliage ? float2(px) : jitteredLookup(cam, px, pos, n, depth, invDepth, blue2);
    ProbeFootprint q = probeFootprint(xy, grid, frame);
    Probe* probes = (Probe*)pc.probes;
    slots = uint4(0);
    float4 primary;
    [unroll] for (uint k = 0; k < 4; k++) {
        uint2 qc = min(q.base + quadrant(k), grid - 1u);
        uint tile = qc.y * grid.x + qc.x;
        int2 lc = int2(qc) - tileOrigin;
        uint ldsIdx = uint(lc.y) * 5u + uint(lc.x);
        float4 basePosDepth = sResolveProbePosDepth[ldsIdx];
        uint slot = tile;
        float wx = q.weight(k) * probePrimaryWeight(
            pos, n, depth, invDepth, invFoliageDepth, foliage, basePosDepth);
        if (wx < MIN_PROBE_WEIGHT) {
            uint2 span = sResolveAdaptiveSpan[ldsIdx];
            [loop] for (uint j = 0; j < span.y; j++) {
                Probe p = probes[span.x + j];
                float tent = adaptiveTent(xy, p, size.x);
                // `probePrimaryWeight <= 1.0`, so any candidate with `tent <= wx` cannot win.
                if (tent <= wx) continue;
                float candX = tent * probePrimaryWeight(
                    pos, n, depth, invDepth, invFoliageDepth, foliage, float4(p.position, p.depth));
                if (candX > wx) {
                    slot = span.x + j;
                    wx = candX;
                }
            }
        }
        slots[k] = slot;
        primary[k] = wx;
    }
    if (dot(primary, 1.0) >= MIN_PROBE_WEIGHT) {
        weights = primary;
        return true;
    }
    // Cold fallback path (<1% of pixels): evaluate softer plane weight for the 4 selected probes.
    uint uCount = uniformCount(grid);
    float4 fallback;
    [unroll] for (uint k = 0; k < 4; k++) {
        uint slot = slots[k];
        float tent;
        float4 posDepth;
        if (slot < uCount) {
            tent = q.weight(k);
            uint2 qc = min(q.base + quadrant(k), grid - 1u);
            int2 lc = int2(qc) - tileOrigin;
            posDepth = sResolveProbePosDepth[uint(lc.y) * 5u + uint(lc.x)];
        } else {
            Probe p = probes[slot];
            tent = adaptiveTent(xy, p, size.x);
            posDepth = float4(p.position, p.depth);
        }
        fallback[k] = tent * probeFallbackWeight(
            pos, n, depth, invDepth, invFoliageDepth, foliage, posDepth);
    }
    weights = fallback;
    return dot(weights, 1.0) >= MIN_PROBE_WEIGHT;
}

IrradianceLookup resolveIrradianceLookupUnit(float3 n) {
    float r = sqrt(saturate(1.0 - abs(n.z)));
    float y = r > 0.0 ? r * (0.6366197723675813 * atan2(abs(n.y), abs(n.x))) : 0.0;
    float2 a = float2(r - y, y);
    if (n.z < 0.0) a = 1.0 - a.yx;
    float2 uv = saturate(0.5 + 0.5 * a * octSignNotZero(n.xy)) * GI_INTERIOR + 0.5;
    IrradianceLookup lookup = { uint(uv.x) + uint(uv.y) * GI_EDGE, frac(uv) };
    return lookup;
}

void resolveIrradianceLookupDual(float3 n, out IrradianceLookup front, out IrradianceLookup back) {
    float r = sqrt(saturate(1.0 - abs(n.z)));
    float y = r > 0.0 ? r * (0.6366197723675813 * atan2(abs(n.y), abs(n.x))) : 0.0;
    float2 a = float2(r - y, y);
    float2 aF = n.z < 0.0 ? 1.0 - a.yx : a;
    float2 aB = -n.z < 0.0 ? 1.0 - a.yx : a;
    float2 uvF = saturate(0.5 + 0.5 * aF * octSignNotZero(n.xy)) * GI_INTERIOR + 0.5;
    float2 uvB = saturate(0.5 + 0.5 * aB * octSignNotZero(-n.xy)) * GI_INTERIOR + 0.5;
    front.index = uint(uvF.x) + uint(uvF.y) * GI_EDGE;
    front.f = frac(uvF);
    back.index = uint(uvB.x) + uint(uvB.y) * GI_EDGE;
    back.f = frac(uvB);
}

GatherHistory resolveReprojectGather(GpuCamera cam, uint2 px, float rawNdv, bool foliage,
                                     float4 motion, uint lights, float blueRand, bool histValid) {
    GatherHistory old = (GatherHistory)0;
    if (!histValid || motion.z <= 0 || motion.w <= 0) return old;
    float2 previous = previousPixel(cam, float2(px), motion);
    uint2 extent = cam.screen_and_counts.xy;
    if (!all(previous >= 0) || !all(previous < extent)) return old;
    int2 base = int2(floor(previous));
    float2 f = frac(previous);
    float limit = gatherDepthTolerance(motion.z, rawNdv, foliage, blueRand);
    float total = 0;
    [unroll] for (uint i = 0; i < 4; i++) {
        int2 offset = int2(i & 1, i >> 1);
        int2 q = base + offset;
        float2 tent = 1 - abs(f - float2(offset));
        float w = tent.x * tent.y;
        if (w <= 0 || any(q >= int2(extent))) continue;
        uint4 tap = ((uint4*)pc.historySrc)[q.x + q.y * extent.x];
        if (!gatherSurfaceTap(tap, uint(motion.w), foliage, motion.z, limit, lights)) continue;
        GatherState state = unpackGatherState(tap.y >> 16);
        old.color += float3(unpackPair(tap.x), unpackPair(tap.y).x) * w;
        old.state.frames += state.frames * w;
        old.state.fast += state.fast * w;
        total += w;
    }
    old.valid = total > 1.e-4;
    float inv = rcp(max(1.e-4, total));
    old.color *= inv;
    old.state.frames *= inv;
    old.state.fast *= inv;
    return old;
}

[shader("compute")]
[numthreads(16, 16, 1)]
void cs_resolve(uint3 id : SV_DispatchThreadID, uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 extent = cam.screen_and_counts.xy;
    uint2 grid = probeGrid(extent);
    int2 tileOrigin = int2(group.xy) - 2;
    if (lane < 25u) {
        int2 q = clamp(tileOrigin + int2(lane % 5u, lane / 5u), int2(0), int2(grid) - 1);
        uint tile = uint(q.y) * grid.x + uint(q.x);
        Probe p = ((Probe*)pc.probes)[tile];
        sResolveProbePosDepth[lane] = float4(p.position, p.depth);
        sResolveAdaptiveSpan[lane] = adaptiveMap(pc.probes, grid)[tile];
    }
    if (lane < 8u) sResolveCounters[lane] = 0u;
    if (lane == 0u) {
        if (all(group.xy == 0u)) stampPixels(cam, pc.historyDst, traceMode(cam));
        sResolveHistoryValid = historyValid(cam) ? 1u : 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    bool cPixel = false;
    bool cGap = false;
    bool cSurfRescue = false;
    bool cHistRescue = false;
    bool cValid = false;
    bool cReuse = false;
    bool cMoving = false;
    bool cLimited = false;

    if (all(id.xy < extent)) {
        uint idx = id.x + id.y * extent.x;
        float3 pos = 0;
        float3 n = 0;
        float3 color = 0;
        float rough = 0, metal = 0, alpha = 0;
        bool isSggx = false;
        uint shading = 0;
        float rawNdv = 0;
        float diffuseScale = 0;
        bool surfaceOk = reconstructWorldPosFromVis64(cam, pc.vis, id.xy, extent, pos)
            && unpackGbufNormal(gTextures[pc.gbuf >> 16].Load(int3(id.xy, 0)), n, rough, isSggx, alpha);
        if (surfaceOk) {
            unpackGbufAlbedo(gTextures[pc.gbuf & 65535u].Load(int3(id.xy, 0)), color, shading, metal);
            surfaceOk = shading != SHADING_EMITTER && metal < 1.0 && any(color > 0.0);
        }
        if (surfaceOk) {
            uint matIdx = surfaceKey(cam, id.xy) & 1023u;
            GpuMaterial* mats = (GpuMaterial*)cam.cull_materials_bda;
            float4 coat = mats[matIdx].coat;
            float transmission = mats[matIdx].medium.x;
            float r = (coat.w - 1.0) / (coat.w + 1.0);
            float f0Dielectric = r * r;
            rawNdv = dot(n, normalize(-pos));
            float ndv = max(rawNdv, 0.004);
            float f0R = lerp(f0Dielectric, color.r, metal);
            float oneMinusNdv = saturate(1.0 - ndv);
            float f2 = oneMinusNdv * oneMinusNdv;
            float f_dielectric = f0R + (max(1.0 - rough, f0R) - f0R) * (f2 * f2 * oneMinusNdv);
            float coatTrans = 1.0 - coat.x * schlick(ndv, 0.04);
            diffuseScale = (1.0 - f_dielectric) * (1.0 - metal) * (1.0 - transmission) * coatTrans;
            surfaceOk = any(saturate(color) * diffuseScale > 0.0);
        }
        if (!surfaceOk) {
            ((uint4*)pc.historyDst)[idx] = 0;
            if (pc.rayLights != 0) ((uint*)pc.rayLights)[idx] = packPair(float2(65504, 0));
        } else {
            uint frame = cam.screen_and_counts.w;
            float2 blue2;
            float blueRand;
            blueSampleAndScalar(pc.noise, id.xy, frame, blue2, blueRand);
            bool foliage = shading == SHADING_FOLIAGE;
            float depth = abs(mul(cam.view, float4(pos, 1.0)).z);
            uint4 slots;
            float4 weights;
            bool covered = gatherProbeFootprint(
                cam, id.xy, tileOrigin, grid, pos, n, depth, foliage, blue2, slots, weights);
            float3 value = 0;
            float2 guide = 0;
            if (covered) {
                Probe* probes = (Probe*)pc.probes;
                if (foliage) {
                    IrradianceLookup front, back;
                    resolveIrradianceLookupDual(n, front, back);
                    float3 albedo = gTextures[pc.gbuf & 65535u].Load(int3(id.xy, 0)).rgb;
                    float3 tint = leafTransmissionTint(albedo);
                    float totalW = 0.0;
                    [unroll] for (uint k = 0; k < 4; k++) {
                        float wk = weights[k];
                        if (wk <= 1.e-4) continue;
                        uint slot = slots[k];
                        value += (readIrradiance(pc.scratch, slot, front) +
                                  tint * readIrradiance(pc.scratch, slot, back)) * wk;
                        guide += probes[slot].phaseOrGuide * wk;
                        totalW += wk;
                    }
                    float invW = rcp(max(totalW, 1.e-4));
                    value *= invW;
                    guide *= invW;
                } else {
                    uint pick = chooseProbe(weights, blueRand);
                    uint slot = slots[pick];
                    value = readIrradiance(pc.scratch, slot, resolveIrradianceLookupUnit(n));
                    guide = probes[slot].phaseOrGuide;
                }
            }
            float4 motion = gTextures[pc.motion].Load(int3(id.xy, 0));
            if (!covered) {
                cGap = true;
                if (pc.cache != 0 && !movingReceiver(cam, pos, id.xy, motion)) {
                    uint key = surfaceKey(cam, id.xy);
                    GpuMaterial m = surfaceMaterial(cam, key & 1023u);
                    float3 emission = coverageEmission(m, key);
                    float3 albedo = gTextures[pc.gbuf & 65535u].Load(int3(id.xy, 0)).rgb;
                    SurfaceRecord rec = makeSurface(
                        cam, pos, n, m.revision, saturate(albedo) * diffuseScale, emission);
                    RadianceRecord sample;
                    if (readCache(cam, pc.cache, rec, sample) && sample.samples >= 2u &&
                        frame - sample.frame <= 5u) {
                        value = unpackRadiance(sample.incoming);
                        if (pc.tlas != 0) value = max(0.0, value - evalSkyLightSH(cam.skySh, n));
                        covered = true;
                        cSurfRescue = true;
                    }
                }
            }
            cPixel = true;

            float change = pc.historySrc != 0 ? gatherFastRate(guide.y) : 0.0;
            if (pc.rayLights != 0) {
                float distance = guide.x > 1.e-5 ? min(1.0 / guide.x, 65504.0) : 65504.0;
                float bias = change * saturate(lightLuma(value.rgb) * 2.0);
                ((uint*)pc.rayLights)[idx] = packPair(float2(distance, bias));
            }
            uint lights = historyLighting(cam, pos);
            GatherHistory old = resolveReprojectGather(
                cam, id.xy, rawNdv, foliage, motion, lights, blueRand, sResolveHistoryValid != 0u);
            GatherState state = (GatherState)0;
            float3 diffuse = value;
            if (old.valid) {
                state = advanceGather(old.state, guide.y);
                diffuse = lerp(old.color, value, gatherAlpha(state.frames, covered));
            }
            bool rescued = !covered && old.valid;
            ((uint4*)pc.historyDst)[idx] = (covered || rescued)
                ? encodeGatherPixel(diffuse, depth, motion.w, state, foliage, lights)
                : uint4(0);
            cHistRescue = rescued;
            cValid = covered;
            cReuse = old.valid;
            cMoving = state.fast > 0.0;
            cLimited = old.valid && state.frames + 1.e-4 < min(old.state.frames + 1.0, GATHER_HISTORY_LIMIT);

            float4 indirect = gStorageImages[pc.indirect][id.xy];
            indirect.rgb += diffuseScale * diffuse;
            gStorageImages[pc.indirect][id.xy] = indirect;
        }
    }

    uint w0 = WaveActiveCountBits(cPixel);
    uint w1 = WaveActiveCountBits(cGap);
    uint w2 = WaveActiveCountBits(cSurfRescue);
    uint w3 = WaveActiveCountBits(cHistRescue);
    uint w4 = WaveActiveCountBits(cValid);
    uint w5 = WaveActiveCountBits(cReuse);
    uint w6 = WaveActiveCountBits(cMoving);
    uint w7 = WaveActiveCountBits(cLimited);
    if (WaveIsFirstLane()) {
        if (w0 != 0u) InterlockedAdd(sResolveCounters[0], w0);
        if (w1 != 0u) InterlockedAdd(sResolveCounters[1], w1);
        if (w2 != 0u) InterlockedAdd(sResolveCounters[2], w2);
        if (w3 != 0u) InterlockedAdd(sResolveCounters[3], w3);
        if (w4 != 0u) InterlockedAdd(sResolveCounters[4], w4);
        if (w5 != 0u) InterlockedAdd(sResolveCounters[5], w5);
        if (w6 != 0u) InterlockedAdd(sResolveCounters[6], w6);
        if (w7 != 0u) InterlockedAdd(sResolveCounters[7], w7);
    }
    GroupMemoryBarrierWithGroupSync();
    if (lane < 8u) {
        uint total = sResolveCounters[lane];
        if (total != 0u) {
            InterlockedAdd(((uint*)viewFeedback(cam))[GI_RESOLVE_FB_SLOTS[lane]], total);
        }
    }
}
