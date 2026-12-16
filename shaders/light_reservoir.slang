// Four disjoint streams of live candidates. Rotate the lanes instead of
// indexing a per-thread array. A reservoir with one member is exact. For
// longer streams, inverse probability is the stream mass / selected mass.
struct LightSampleSet {
    uint4 id;
    float4 mass, total;
};
void considerLight(inout LightSampleSet s, uint id, float mass, float random) {
    float total = s.total.w + mass;
    bool take = random * total < mass || s.total.w == 0;
    s.id = uint4(take ? id : s.id.w, s.id.xyz);
    s.mass = float4(take ? mass : s.mass.w, s.mass.xyz);
    s.total = float4(total, s.total.xyz);
}
uint popLight(inout LightSampleSet s, out float inversePdf) {
    uint id = s.id.x;
    inversePdf = s.total.x / max(s.mass.x, 1e-20);
    s.id = s.id.yzwx;
    s.mass = s.mass.yzwx;
    s.total = s.total.yzwx;
    return id;
}

// Keep the strongest candidate aside until we know its share of the
// proposal. This avoids pouring a very bright highlight and many small
// emitters into the same stratum, then amplifying the rare weak samples.
struct DominantLight {
    uint id;
    float mass, strength, total;
};
void offerLight(inout LightSampleSet s, inout DominantLight best, uint id, float strength,
                float guide, float random) {
    // A moving occluder can reveal the dominant lamp in one frame. Do
    // not let old visibility demote this test. Guide only the remaining rays.
    float mass = strength * guide;
    best.total += strength;
    if (strength > best.strength) {
        best.strength = strength;
        uint oldId = best.id;
        float oldMass = best.mass;
        best.id = id;
        best.mass = mass;
        id = oldId;
        mass = oldMass;
    }
    if (mass > 0) considerLight(s, id, mass, random);
}
void finishLights(inout LightSampleSet s, DominantLight best, float random) {
    if (best.mass <= 0) return;
    // The four streams reserve at most one ray for a dominant emitter.
    // Re-sample the union of two smaller streams by *total* mass. Their
    // chosen sample retains its original mass for the reciprocal PDF.
    if (s.total.w > 0 && best.strength * 4 > best.total) {
        float combined = s.total.z + s.total.w;
        if (random * combined < s.total.w) {
            s.id.z = s.id.w;
            s.mass.z = s.mass.w;
        }
        s.total.z = combined;
        s.id.w = best.id;
        s.mass.w = best.mass;
        s.total.w = best.mass;
    } else {
        considerLight(s, best.id, best.mass, random);
    }
}

// A tile remembers which shadowed emitters were tested and which were visible.
// These masks can only affect the next proposal. Even a false positive from a
// hash collision still gets its own current-frame visibility and PDF.
struct VisibilityGuide {
    uint4 tested, visible;
};
uint4 guideStamp(GpuCamera cam) {
    return uint4(cam.screen_and_counts.xy, cam.surfaceEpoch, cam.screen_and_counts.w);
}
VisibilityGuide readGuide(GpuCamera cam, uint64_t address, float2 uv, float4 motion) {
    VisibilityGuide empty = (VisibilityGuide)0;
    if (address == 0 || motion.z <= 0 || (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) != 0)
        return empty;
    uint4 stamp = *((uint4*)address);
    stamp.w++;
    if (any(stamp != guideStamp(cam))) return empty;
    float2 prev = uv - motion.xy + 0.5 * (cam.jitter_and_flags.xy - cam.previousJitter);
    if (any(prev < 0) || any(prev >= 1)) return empty;
    uint2 size = cam.screen_and_counts.xy;
    uint2 tile = uint2(prev * size) / 8;
    return ((VisibilityGuide*)(address + 16))[tile.y * ((size.x + 7) / 8) + tile.x];
}
float guideWeight(VisibilityGuide guide, uint key) {
    uint word = (key >> 5) & 3u;
    uint bit = 1u << (key & 31u);
    if ((guide.tested[word] & bit) == 0) return 0.6;
    return (guide.visible[word] & bit) != 0 ? 1.0 : 0.12;
}
void observeLight(inout VisibilityGuide tile, uint key, bool visible) {
    uint4 flag = select(uint4(0,1,2,3) == ((key >> 5) & 3u), 1u << (key & 31u), 0u);
    tile.tested |= flag;
    if (visible) tile.visible |= flag;
}
// Every wave belongs to one 8x8 group. Reduce votes before a small number
// of tile-local atomics. Lanes outside the viewport need no group barrier.
void publishGuide(uint64_t address, uint tile, VisibilityGuide votes) {
    uint4 tested = WaveActiveBitOr(votes.tested);
    uint4 visible = WaveActiveBitOr(votes.visible);
    if (WaveIsFirstLane()) {
        uint* data = (uint*)(address + 16) + 8 * tile;
        [unroll] for (uint i = 0; i < 4; ++i) {
            if (tested[i] != 0) InterlockedOr(data[i], tested[i]);
            if (visible[i] != 0) InterlockedOr(data[4+i], visible[i]);
        }
    }
}

// Compare only emitters observed on both frames. Skipping a lamp or
// changing the sample pattern alone says nothing about its visibility.
uint votesIn(uint4 mask) {
    uint4 v = countbits(mask);
    return v.x + v.y + v.z + v.w;
}
bool visibilityChanged(VisibilityGuide now, VisibilityGuide last) {
    uint4 common = now.tested & last.tested;
    uint4 blocked = common & ~last.visible;
    uint4 lit = common & last.visible;
    uint open = votesIn(blocked & now.visible);
    uint close = votesIn(lit & ~now.visible);
    // A formerly hidden bank is intentionally sampled less. Compare
    // support within each population, or its many visible neighbors can
    // hide a real disocclusion. A single soft edge is never a quorum.
    return (open >= 3 && open * 2 >= votesIn(blocked) && open > 2*close) ||
           (close >= 3 && close * 5 >= votesIn(lit) && close > 2*open);
}
