// Input is scene-linear. Only the display transform calls exposeScene().
float3 finiteScene(float3 color) {
    return all(isfinite(color)) ? clamp(color,0.0,65504.0) : float3(0);
}
float3 exposeScene(float3 color,float ev) {
    return finiteScene(color)*exp2(clamp(ev,-32.0,32.0));
}

uint luminanceBin(float3 hdr) {
    float y=dot(finiteScene(hdr),float3(0.2126,0.7152,0.0722));
    // Bin zero is explicitly excluded. 63 useful bins cover 24 stops.
    if (y<0.000244140625) return 0u;
    return min(1u+uint(saturate((log2(y)+12.0)/24.0)*63.0),63u);
}
float binLogLuminance(uint bin) {
    return -12.0+(float(bin)-0.5)*(24.0/63.0);
}
float adaptTo(float previous, float target,float dt,bool reset) {
    if(reset || !isfinite(previous) || !isfinite(dt)) return target;
    float rate=target>previous ? 1.8 : 2.6;
    return lerp(previous,target,1-exp(-max(0.0,dt)*rate));
}

// HDR alpha stays below 0.5 for all sky. Subpixel light sources keep their
// history across jitter phases. RGB-only Niagara draws preserve this tag.
static const float SKY_LIGHT_ALPHA = 0.25;

// Current-frame 3x3 footprint in perceptual space.
struct DisplayFootprint {
    float3 current;
    float3 low;
    float3 high;
    float changeSum;
    float maxAlpha;
};

bool openSky(DisplayFootprint f) {
    return f.maxAlpha == 0.0;
}

float resolveChange(float alpha, float3 previous, DisplayFootprint f, float stationaryDetail) {
    // The sky ray cannot reproject a moving sprite. A new or departing
    // sprite must respond even if one adjacent pixel still contains it.
    bool skyOnly = openSky(f);
    float3 residual = abs(previous - (skyOnly ? f.current : clamp(previous, f.low, f.high)));
    float error = max(residual.x, max(residual.y, residual.z));
    // A single stochastic hit or jittered silhouette is weak evidence of
    // a new reflection. Require coherent agreement on opaque surfaces.
    // A high-contrast stationary footprint can change every hit together
    // under subpixel jitter. Respect the same detail bound as history clipping.
    float agreement = skyOnly ? 1.0
        : saturate(alpha - 1.0) * smoothstep(3.5, 7.5, f.changeSum) * (1.0 - stationaryDetail);
    return agreement * smoothstep(0.035, 0.21, error);
}

// Eight FP16 exponents [1,256) encode 32 surface buckets, four states
// and 64 contrast levels. The history tag is point sampled. Sky stays below
// 0.5 and a surface without a valid tag stores exactly 0.5.
static const uint DISPLAY_CLAMP_UP = 1u;
static const uint DISPLAY_CLAMP_DOWN = 2u;
static const uint DISPLAY_SURFACE_SWITCH = 3u;
struct DisplayHistory {
    uint surface;
    uint state;
    float contrast;
};
uint displaySurface(float motionTag) {
    return motionTag > 0 ? 1u + ((uint(motionTag) - 1u) & 31u) : 0u;
}
float packDisplayHistory(bool sky, DisplayHistory h) {
    if (sky) return 0.25 * saturate(h.contrast);
    if (h.surface == 0u) return 0.5;
    uint key = (h.surface - 1u) * 4u + h.state;
    uint range = uint(round(63.0 * saturate(h.contrast)));
    // Normalized fp16 values are exactly representable in fp32 with the
    // bottom 13 mantissa bits clear. No native 16-bit arithmetic required.
    return asfloat(asuint(1.0) + (((key << 6) + range) << 13));
}
DisplayHistory unpackDisplayHistory(float alpha) {
    DisplayHistory h = (DisplayHistory)0;
    if (alpha >= 1 && alpha < 256) {
        uint bits = (asuint(alpha) - asuint(1.0)) >> 13;
        h.surface = (bits >> 6) / 4u + 1u;
        h.state = (bits >> 6) % 4u;
        h.contrast = float(bits & 63u) / 63.0;
    } else if (alpha < 0.5) {
        h.contrast = saturate(alpha * 4);
    }
    return h;
}

// At a subpixel boundary, jitter can alternate the two stationary surfaces
// under a pixel. The first change is still a disocclusion. Only a second
// consecutive switch of valid tags can preserve coverage across that edge.
float displayCoverage(DisplayHistory prior, inout DisplayHistory next,
                      float speed, bool jittered) {
    if (!jittered || next.surface == 0u || prior.surface == 0u ||
        next.surface == prior.surface || speed >= 0.09) return 0;
    next.state = DISPLAY_SURFACE_SWITCH;
    return prior.state == DISPLAY_SURFACE_SWITCH ? 1 - smoothstep(0.01, 0.09, speed) : 0;
}

// One jitter phase can line up a row of subpixel bevels across all nine
// taps. Continue integrating the current sample, but only force history to
// that side of the box when the excursion persists on the same surface.
float deferDisplayClamp(DisplayHistory prior, inout DisplayHistory next,
                        float3 shift, float speed, bool jittered, float reactive) {
    float up = max(shift.x, max(shift.y, shift.z));
    float down = max(-shift.x, max(-shift.y, -shift.z));
    float jump = max(up, down);
    if (!jittered || next.surface == 0u || prior.surface != next.surface ||
        speed >= 0.09 || reactive >= 1.0 || jump <= 0.005) return 0;
    next.state = up > down ? DISPLAY_CLAMP_UP : DISPLAY_CLAMP_DOWN;
    if (next.state == prior.state) return 0;
    return 1 - smoothstep(0.01, 0.09, speed);
}
