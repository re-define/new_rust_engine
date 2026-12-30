// Final gather uses the same receiver-plane metric and four columns as the
// placement passes. Jitter is allowed to move the lookup, never the surface.

float2 jitteredLookup(GpuCamera cam,uint2 px,Surface s,float depth) {
    uint2 size=cam.screen_and_counts.xy;
    float amplitude=PROBE_SPACING*lerp(1.,0.5,saturate((depth-5.)/5.));
    float2 jitter=blueSample(pc.noise,px,cam.screen_and_counts.w)*2.-1.;
    float2 xy=clamp(float2(px)+jitter*amplitude,0.,float2(size-1));
    float3 point;
    // Exact equivalence to `exp2(-1000000 * err2) > 0.01`: `err2 < log2(100) / 1000000`.
    if(reconstructWorldPosFromVis64(cam,pc.vis,uint2(xy),size,point) &&
        planeErrorSquared(point-s.p,s.n,depth)<6.64385619e-6)return xy;
    return float2(px);
}

bool gatherProbeFootprint(GpuCamera cam,uint2 px,Surface s,float depth,
                          out uint4 slots,out float4 weights,out float2 guides[4]) {
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    uint frame=cam.screen_and_counts.w;
    bool foliage=s.shading==SHADING_FOLIAGE;
    // Curled foliage has no coherent 16px tangent plane; skip lookup jitter.
    float2 xy=foliage?float2(px):jitteredLookup(cam,px,s,depth);
    ProbeFootprint q=probeFootprint(xy,grid,frame);
    Probe* probes=(Probe*)pc.probes;
    slots=uint4(0);
    float4 primary,fallback;
    [unroll]for(uint k=0;k<4;k++) {
        uint2 tc=min(q.base+quadrant(k),grid-1u);
        uint tile=tc.y*grid.x+tc.x;
        Probe baseProbe=probes[tile];
        uint slot=tile;
        float2 guide=baseProbe.guide;
        float2 w=q.weight(k)*probeSupportWeights(s.p,s.n,depth,foliage,baseProbe);
        if(w.x<MIN_PROBE_WEIGHT) {
            uint2 span=adaptiveMap(pc.probes,grid)[tile];
            [loop]for(uint j=0;j<span.y;j++) {
                Probe p=probes[span.x+j];
                float tent=adaptiveTent(xy,p,size.x);
                // `probeSupportWeights <= 1.0`, so any candidate with `tent <= w.x` cannot win.
                if(tent<=w.x)continue;
                float2 candidate=tent*probeSupportWeights(s.p,s.n,depth,foliage,p);
                if(candidate.x>w.x) {
                    slot=span.x+j;
                    w=candidate;
                    guide=p.guide;
                }
            }
        }
        slots[k]=slot;
        guides[k]=guide;
        primary[k]=w.x;
        fallback[k]=w.y;
    }
    weights=dot(primary,1.)>=MIN_PROBE_WEIGHT?primary:fallback;
    return dot(weights,1.)>=MIN_PROBE_WEIGHT;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 extent=cam.screen_and_counts.xy;
    if(all(id.xy==0))stampPixels(cam,pc.historyDst,traceMode(cam));
    if(any(id.xy>=extent))return;
    uint idx=id.x+id.y*extent.x;
    Surface s;
    if(!loadSurface(cam,id.xy,s) || !any(s.diffuse>0)) {
        ((uint4*)pc.historyDst)[idx]=0;
        if(pc.rayLights!=0)((uint*)pc.rayLights)[idx]=packPair(float2(65504,0));
        return;
    }
    float4 motion=gTextures[pc.motion].Load(int3(id.xy,0));
    float depth=abs(mul(cam.view,float4(s.p,1)).z);
    uint4 slots;
    float4 weights;
    float2 guides[4];
    bool covered=gatherProbeFootprint(cam,id.xy,s,depth,slots,weights,guides);
    float3 value=0;
    float2 guide=0;
    if(covered) {
        if(s.shading==SHADING_FOLIAGE) {
            IrradianceLookup front=irradianceLookup(s.n);
            IrradianceLookup back=irradianceLookup(-s.n);
            float3 tint=leafTransmissionTint(s.base);
            float totalW=0;
            [unroll]for(uint k=0;k<4;k++) {
                float wk=weights[k];
                if(wk<=1.e-4)continue;
                uint slot=slots[k];
                value+=(readIrradiance(pc.scratch,slot,front)+
                        tint*readIrradiance(pc.scratch,slot,back))*wk;
                guide+=guides[k]*wk;
                totalW+=wk;
            }
            float invW=rcp(max(totalW,1.e-4));
            value*=invW;
            guide*=invW;
        } else {
            uint pick=chooseProbe(weights,blueScalar(pc.noise,id.xy,cam.screen_and_counts.w));
            value=readIrradiance(pc.scratch,slots[pick],irradianceLookup(s.n));
            guide=guides[pick];
        }
    }
    if(!covered) {
        incrementCounter(viewFeedback(cam),FB_GI_GAPS);
        if(pc.cache!=0 && !movingReceiver(cam,s.p,id.xy,motion)) {
            RadianceRecord sample;
            if(readCache(cam,pc.cache,describe(cam,s),sample) && sample.samples>=2u &&
                cam.screen_and_counts.w-sample.frame<=5u) {
                value=unpackRadiance(sample.incoming);
                if(pc.tlas!=0)value=max(0.0,value-evalSkyLightSH(cam.skySh,s.n));
                covered=true;
                incrementCounter(viewFeedback(cam),FB_GI_SURFACE_RESCUE);
            }
        }
    }
    incrementCounter(viewFeedback(cam),FB_GI_PIXELS);

    float change=pc.historySrc!=0?gatherFastRate(guide.y):0;
    if(pc.rayLights!=0) {
        float distance=guide.x>1.e-5?min(1.0/guide.x,65504.0):65504.0;
        float bias=change*saturate(lightLuma(value.rgb)*2.0);
        ((uint*)pc.rayLights)[idx]=packPair(float2(distance,bias));
    }
    bool rescued;
    float3 diffuse=accumulateGather(cam,id.xy,s,depth,motion,value.rgb,covered,guide.y,rescued);
    if(rescued)incrementCounter(viewFeedback(cam),FB_GI_HISTORY_RESCUE);
    float4 indirect = gStorageImages[pc.indirect][id.xy];
    indirect.rgb += s.diffuseScale * diffuse;
    gStorageImages[pc.indirect][id.xy] = indirect;
}
