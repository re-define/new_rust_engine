#ifndef TUBE_LIGHT_INCLUDED
#define TUBE_LIGHT_INCLUDED

// Per-sample importance distribution along a TubeArea light (`ltype == 5u`,
// `length = shape_params.y > 0`). Combines two zero-trig Student-t
// `(1 + x^2)^(-3/2)` components directly in spine coordinate `s in [sMin, sMax]`:
//   - Diffuse component centered at the perpendicular projection `sPerp`
//     with scale `dEff = max(dPerp, radius)` (matches `cos / d^2` exactly
//     for surfaces parallel to the tube).
//   - Specular component centered at the closest spine point `sR` to the
//     reflection ray `R`, scaled by the local half-vector derivative `||dH/ds||`
//     and effective GGX width (bounding specular variance across long strips).
// Both `cs_visibility` and `cs_main` reconstruct the exact same `(s, pdfS, surfacePt)`
// from the packet receiver `(p, n, rough, clipHorizon)` and stratified `uv`.

bool isTubeLight(GpuLight l) {
    return uint(l.dir_and_type.w + 0.5) == 5u && l.shape_params.y > 0.0;
}

float tubeStudentCdf(float s, float center, float scale) {
    float x = (s - center) / scale;
    return x * rsqrt(1.0 + x * x);
}

float tubeStudentSample(float sMin, float sMax, float center, float scale, float y0, float dy, float u) {
    if (dy < 1e-3) return lerp(sMin, sMax, u);
    float y = clamp(y0 + u * dy, -0.99999, 0.99999);
    float s = center + scale * y * rsqrt(max((1.0 - y) * (1.0 + y), 1e-10));
    return clamp(s, sMin, sMax);
}

float tubeStudentPdf(float s, float sMin, float sMax, float center, float scale, float dy) {
    if (dy < 1e-3) return rcp(max(sMax - sMin, 1e-6));
    float x = (s - center) / scale;
    float inv = rsqrt(1.0 + x * x);
    return (inv * inv * inv) / max(dy * scale, 1e-12);
}

struct TubeDistribution {
    float3 c0;
    float3 axis;
    float radius;
    float sMin;
    float sMax;
    float sPerp;
    float dEff;
    float yd0;
    float dyd;
    float sR;
    float sigmaS;
    float ys0;
    float dys;
    float wSpec;
    bool valid;
};

TubeDistribution makeTubeDistribution(GpuLight l, float3 p, float3 n, float rough, bool clipHorizon) {
    TubeDistribution d = (TubeDistribution)0;
    float lengthTube = max(l.shape_params.y, 0.0);
    if (lengthTube <= 0.0) return d;

    float3 axis = normalize(l.dir_and_type.xyz);
    float halfLen = 0.5 * lengthTube;
    float radius = max(l.shape_params.x, 0.05);
    float3 c0 = l.pos_and_range.xyz - p;

    float sMin = -halfLen;
    float sMax = halfLen;
    if (clipHorizon) {
        // Clip below `-radius` so the finite tube cylinder protruding above the
        // receiver horizon is retained and minor stride-2 normal differences stay covered.
        float n0 = dot(n, c0);
        float na = dot(n, axis);
        if (na > 1e-6) sMin = max(sMin, (-n0 - radius) / na);
        else if (na < -1e-6) sMax = min(sMax, (-n0 - radius) / na);
        else if (n0 <= -radius) sMin = sMax;
    }
    if (sMax <= sMin + 1e-5) return d;

    float sPerp = -dot(c0, axis);
    float3 pPerp = c0 + axis * sPerp;
    float dEff = max(length(pPerp), radius);
    float yd0 = tubeStudentCdf(sMin, sPerp, dEff);
    float yd1 = tubeStudentCdf(sMax, sPerp, dEff);

    // Closest point on the visible sub-segment `[sMin, sMax]` to the reflection ray `R`.
    float pLen2 = dot(p, p);
    float3 V = (pLen2 > 1e-8) ? (-p * rsqrt(pLen2)) : n;
    float3 R = reflect(-V, n);
    float3 L0 = c0 + axis * sMin;
    float span = sMax - sMin;
    float3 Ld = axis * span;
    float rDotLd = dot(R, Ld);
    float tNum = dot(R, L0) * rDotLd - dot(L0, Ld);
    float tDen = dot(Ld, Ld) - rDotLd * rDotLd;
    float sR = sMin + saturate(tNum / max(tDen, 1e-6)) * span;
    float3 qR = c0 + axis * sR;
    float dR = max(length(qR), radius);
    float3 LR = qR / dR;

    // Local half-vector angular rate `||dH/ds||` matches the GGX peak width along the spine.
    float3 hv = V + LR;
    float hvLen = max(length(hv), 1e-4);
    float3 HR = hv / hvLen;
    float3 dLds = (axis - dot(axis, LR) * LR) / dR;
    float3 dHds = (dLds - dot(dLds, HR) * HR) / hvLen;
    float rateS = max(length(dHds), 1e-4);

    // `0.045` tracks the `max(pi * d^2, 1e-5)` peak floor in `distributionGGXAlpha2`.
    float aEff = max(saturate(max(rough * rough, 0.004) + radius / max(2.0 * dR, 0.1)), 0.045);
    float ndhR = saturate(dot(n, HR));
    float missH = sqrt(saturate(1.0 - ndhR * ndhR));
    float sigmaS = max(sqrt(aEff * aEff + missH * missH) / rateS, radius);
    float ys0 = tubeStudentCdf(sMin, sR, sigmaS);
    float ys1 = tubeStudentCdf(sMax, sR, sigmaS);

    d.c0 = c0;
    d.axis = axis;
    d.radius = radius;
    d.sMin = sMin;
    d.sMax = sMax;
    d.sPerp = sPerp;
    d.dEff = dEff;
    d.yd0 = yd0;
    d.dyd = yd1 - yd0;
    d.sR = sR;
    d.sigmaS = sigmaS;
    d.ys0 = ys0;
    d.dys = ys1 - ys0;
    d.wSpec = 0.5;
    d.valid = true;
    return d;
}

struct TubeSample {
    float s;
    float pdfS;
    float3 surfacePt;
};

// Spine-only sample for BRDF integration (`resolveSelected` / `evalTubeQuad`):
// skips the cylinder surface point (`length`/`cross`/`rsqrt`/`sqrt`/`buildTangentBasis`).
void sampleTubeSpine(TubeDistribution dist, float uvY, out float s, out float pdfS) {
    if (dist.wSpec > 0.0 && uvY < dist.wSpec) {
        float u = uvY / dist.wSpec;
        s = tubeStudentSample(dist.sMin, dist.sMax, dist.sR, dist.sigmaS, dist.ys0, dist.dys, u);
    } else {
        float u = (uvY - dist.wSpec) / max(1.0 - dist.wSpec, 1e-6);
        s = tubeStudentSample(dist.sMin, dist.sMax, dist.sPerp, dist.dEff, dist.yd0, dist.dyd, u);
    }
    float pDiff = tubeStudentPdf(s, dist.sMin, dist.sMax, dist.sPerp, dist.dEff, dist.dyd);
    float pSpec = (dist.wSpec > 0.0)
        ? tubeStudentPdf(s, dist.sMin, dist.sMax, dist.sR, dist.sigmaS, dist.dys)
        : 0.0;
    pdfS = (1.0 - dist.wSpec) * pDiff + dist.wSpec * pSpec;
}

TubeSample sampleTube(TubeDistribution dist, float2 uv) {
    TubeSample ts = (TubeSample)0;
    sampleTubeSpine(dist, uv.y, ts.s, ts.pdfS);

    // Place the shadow endpoint on the front cylinder surface at spine coordinate `s`
    // and transverse offset `xi in [-1, 1]` across the tube diameter.
    float3 q = dist.c0 + dist.axis * ts.s;
    float qLen = length(q);
    if (qLen <= dist.radius) {
        ts.surfacePt = float3(0.0);
    } else {
        float3 qDir = q / qLen;
        float3 side = cross(qDir, dist.axis);
        float sideLen2 = dot(side, side);
        float3 tPerp = (sideLen2 > 1e-8) ? (side * rsqrt(sideLen2)) : buildTangentBasis(qDir)[0];
        float xi = uv.x * 2.0 - 1.0;
        float back = sqrt(saturate(1.0 - xi * xi));
        ts.surfacePt = q + tPerp * (xi * dist.radius) - qDir * (back * dist.radius);
    }
    return ts;
}

#ifdef LIGHT_VISIBILITY_INCLUDED
VisibilityQuery tubeVisibilityQuery(TubeSample ts, float radius, float3 p, float3 n) {
    VisibilityQuery q;
    float3 d = ts.surfacePt;
    q.origin = p + n * (dot(n, d) >= 0.0 ? 0.001 : -0.001);
    float dist = length(d);
    q.distance = dist;
    q.direction = d / max(dist, 1e-6);
    q.cone = radius / max(dist, 0.001);
    return q;
}
#endif
#endif
