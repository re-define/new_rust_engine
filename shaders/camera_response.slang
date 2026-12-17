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

// A stochastic hit/miss or a jittered silhouette is weak evidence for a
// change in the reflected scene. A coherent change can still reject all
// history on a stationary surface in one frame. Reuse the existing 3x3
// footprint in perceptual space, before adding stationary edge slack.
float resolveChange(float alpha, float changeSum, float3 previous, float3 low, float3 high) {
    float3 residual = abs(previous - clamp(previous, low, high));
    float error = max(residual.x, max(residual.y, residual.z));
    float agreement = smoothstep(3.5, 7.5, changeSum);
    return saturate(alpha - 1.0) * agreement * smoothstep(0.035, 0.21, error);
}

// Alpha in native RGBA16F history is point sampled. The six positive
// half-float exponents [1,64) hold 32 surface buckets, three directions
// and 64 levels of contrast. Sky stays below 0.5. An invalid tag cannot
// confirm a match. The bucket only gates a one-frame clamp deferral.
struct DisplayHistory {
    uint surface;
    uint direction;
    float contrast;
};
uint displaySurface(float motionTag) {
    return motionTag > 0 ? 1u + ((uint(motionTag) - 1u) & 31u) : 0u;
}
float packDisplayHistory(bool sky, DisplayHistory h) {
    if (sky) return 0.25 * saturate(h.contrast);
    if (h.surface == 0u) return 0.5;
    uint key = (h.surface - 1u) * 3u + h.direction;
    uint range = uint(round(63.0 * saturate(h.contrast)));
    // Normalized fp16 values are exactly representable in fp32 with the
    // bottom 13 mantissa bits clear. No native 16-bit arithmetic required.
    return asfloat(asuint(1.0) + (((key << 6) + range) << 13));
}
DisplayHistory unpackDisplayHistory(float alpha) {
    DisplayHistory h = (DisplayHistory)0;
    if (alpha >= 1 && alpha < 64) {
        uint bits = (asuint(alpha) - asuint(1.0)) >> 13;
        h.surface = (bits >> 6) / 3u + 1u;
        h.direction = (bits >> 6) % 3u;
        h.contrast = float(bits & 63u) / 63.0;
    } else if (alpha < 0.5) {
        h.contrast = saturate(alpha * 4);
    }
    return h;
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
    next.direction = up > down ? 1u : 2u;
    if (next.direction == prior.direction) return 0;
    return (1 - smoothstep(0.01, 0.09, speed)) * (1 - reactive);
}
