// 16 bytes per pixel. RG/B and E[L²], linear Z, 11-bit surface signature,
// 5-bit age (zero is invalid), 9+9-bit oct normal, 14-bit lighting revision.
uint4 encodePixel(float4 value, float depth, float tag, uint age, float3 n,uint lights) {
    if (depth > 65504 || tag == 0 || any(!isfinite(value))) return 0;
    uint flags = packGuide(depth,tag,age);
    return uint4(packPair(value.xy),packPair(value.zw),flags,historyNormal(n,lights));
}

float4 accumulate(GpuCamera cam, uint2 px, float3 n, float4 motion, float4 current,uint lights,
                  bool covered, float change, out uint age) {
    uint64_t fb=viewFeedback(cam);
    accumulateCounter(fb,FB_GI_PIXEL_VALID,uint(covered));
    age = covered ? 1 : 0;
    if (motion.z <= 0 || !historyValid(cam)) return current;
    uint2 extent = cam.screen_and_counts.xy;
    HistoryPlane plane=previousPlane(cam,motion,float2(px),n,lights);
    int2 base=int2(floor(plane.pixel));
    float2 f=frac(plane.pixel);
    float4 sum = 0;
    float weight = 0, frames = 0;
    [unroll] for (int i=0; i<4; ++i) {
        int2 offset = int2(i&1,i>>1);
        int2 tap = base+offset;
        if (any(tap<0) || any(tap>=int2(extent))) continue;
        uint4 data = ((uint4*)pc.historySrc)[tap.x+tap.y*extent.x];
        uint count=data.z>>27;
        float2 tent=1-abs(f-float2(offset));
        float w=tent.x*tent.y*compatible(plane,data.zw,tap);
        if(w<=0)continue;
        sum += float4(unpackPair(data.x),unpackPair(data.y))*w;
        frames += count*w;
        weight += w;
    }
    if (weight < 0.05) return current;
    incrementCounter(fb,FB_GI_PIXEL_REUSE);
    float4 old = sum/weight;
    if (!covered) {
        // A silhouette may miss every probe. Bridge a short gap without
        // ever borrowing a sample from a different object.
        age = uint(frames/weight)*3/4;
        return age > 0 ? old : current;
    }
    // Moments describe luminance. A single saturated red or blue sample
    // should not reject an entire stable history via an RGB peak test.
    float sigma=sqrt(varianceGI(current)+0.40*varianceGI(old));
    float radius=0.035+1.5*sigma;
    float delta=lightLuma(abs(old.rgb-current.rgb));
    float trust=saturate(radius/max(delta,0.0001));
    accumulateCounter(fb,FB_GI_PIXEL_CLAMPED,uint(trust<1));
    accumulateCounter(fb,FB_GI_PIXEL_MOVING,uint(length(motion.xy*extent)>1));
    old=lerp(current,old,trust);
    float limit = lerp(24.0,8.0,saturate(length(motion.xy*extent)/24.0));
    // Shorten only inconsistent irradiance when cones have changed.
    // An empty history or uniform illumination cannot create a response.
    limit=lerp(limit,3.0,change*smoothstep(0.04,0.25,delta));
    age = uint(min(limit,1 + round(frames/weight * saturate(weight*2) * trust)));
    return lerp(old,current,1.0/age);
}
