#include "lighting/direct/direct_brdf.slang"
#include "lighting/direct/tube_light.slang"

struct DirectReceiver {
    float3 p,n,v,reflection,albedo,emission;
    float metal,rough,alpha;
    uint shading,offset;
    Lobes layers;
};
bool loadReceiverBase(GpuCamera cam,uint64_t vis,uint2 px,out DirectReceiver s) {
    s=(DirectReceiver)0;
    float4 n=gTextures[pc.gbuf>>16].Load(int3(px,0));
    bool sggx;
    if(!unpackGbufNormal(n,s.n,s.rough,sggx,s.alpha) ||
        !reconstructWorldPosFromVis64(cam,vis,px,cam.screen_and_counts.xy,s.p))return false;
    unpackGbufAlbedo(gTextures[pc.gbuf&65535].Load(int3(px,0)),s.albedo,s.shading,s.metal);
    if(s.shading==SHADING_EMITTER)return true;
    if(s.shading!=SHADING_FOLIAGE || !sggx)s.alpha=0;
    s.v=normalize(-s.p);
    s.reflection=reflect(-s.v,s.n);
    float2 uv=(float2(px)+0.5)/cam.screen_and_counts.xy;
    s.offset=lightGridOffset(uv,max(-mul(cam.view,float4(s.p,1)).z,LG_Z_NEAR));
    return true;
}
bool loadReceiver(GpuCamera cam,uint64_t vis,uint2 px,out DirectReceiver s) {
    if(!loadReceiverBase(cam,vis,px,s))return false;
    if(s.shading!=SHADING_EMITTER)s.layers=pixelLobes(cam,px,s.emission);
    return true;
}

bool tubeClipsHorizon(DirectReceiver s) {
    return s.shading != SHADING_FOLIAGE && s.shading != SHADING_TOON && s.layers.subsurface <= 0.0;
}

// Precomputed range window / length scale shared across all samples of one TubeArea light.
float tubeWeightScale(GpuLight l, float3 p) {
    float range = max(l.pos_and_range.w, 0.1);
    float3 toClosest = localLightVector(l, 5u, p);
    float closestD2 = dot(toClosest, toClosest);
    if (closestD2 > range * range) return 0.0;
    return lightRangeWindow(closestD2, range) / max(l.shape_params.y, 1e-4);
}

// Evaluate both diffuse and specular BRDF at one spine point `spineS` of a
// TubeArea light, weighted by its Monte Carlo density `1 / (length * pdfS)`.
LightResponse evalTubePointBrdf(
    GpuLight l, DirectReceiver s, float3 axis, float radius, float weightScale,
    float spineS, float pdfS
) {
    if (weightScale <= 0.0 || pdfS <= 1e-12) return (LightResponse)0;
    float3 q = (l.pos_and_range.xyz + axis * spineS) - s.p;
    float d2 = dot(q, q);
    if (d2 < 1e-8) return (LightResponse)0;
    float d = sqrt(d2);
    float3 L = q / d;

    float weight = weightScale / (pdfS * max(d2, radius * radius));
    float3 col = l.color_and_power.rgb * (l.color_and_power.w * weight);
    return evalBrdfAreaNorm(
        s.n, s.v, L, L,
        s.albedo, s.metal, s.rough, s.shading, s.alpha,
        col, 1.0, radius, d, s.layers
    );
}

// Deterministic stratified per-sample quadrature for unshadowed tubes and proposal importance.
LightResponse evalTubeQuad(GpuLight l, DirectReceiver s, uint count) {
    float weightScale = tubeWeightScale(l, s.p);
    if (weightScale <= 0.0) return (LightResponse)0;
    TubeDistribution dist = makeTubeDistribution(l, s.p, s.n, s.rough, tubeClipsHorizon(s));
    if (!dist.valid) return (LightResponse)0;
    LightResponse sum = (LightResponse)0;
    float invCount = rcp(float(count));
    [loop] for (uint j = 0u; j < count; j++) {
        float spineS, pdfS;
        sampleTubeSpine(dist, (float(j) + 0.5) * invCount, spineS, pdfS);
        LightResponse v = evalTubePointBrdf(l, s, dist.axis, dist.radius, weightScale, spineS, pdfS);
        sum.diffuse += v.diffuse * invCount;
        sum.specular += v.specular * invCount;
    }
    return sum;
}

LightResponse localImportanceResponseKnownVec(GpuLight l, uint ltype, float3 toL, float dist2, DirectReceiver s) {
    if (ltype == 5u && l.shape_params.y > 0.0) return evalTubeQuad(l, s, 4u);
    return evalLocalLightKnownVec(l, ltype, toL, dist2, s.p, s.n, s.v, s.reflection, s.albedo, s.metal, s.rough, s.shading, s.alpha, s.layers);
}

LightResponse localImportanceResponse(GpuLight l, DirectReceiver s) {
    if (isTubeLight(l)) return evalTubeQuad(l, s, 4u);
    return evalLocalLight(l, s.p, s.n, s.v, s.reflection, s.albedo, s.metal, s.rough, s.shading, s.alpha, s.layers);
}

LightResponse localResponse(GpuLight l, DirectReceiver s) {
    if (isTubeLight(l)) return evalTubeQuad(l, s, 4u);
    return evalLocalLight(l, s.p, s.n, s.v, s.reflection, s.albedo, s.metal, s.rough, s.shading, s.alpha, s.layers);
}
