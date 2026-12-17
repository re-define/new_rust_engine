// Final gather uses the same receiver-plane metric and four columns as the
// placement passes. Jitter is allowed to move the lookup, never the surface.
float2 jitteredLookup(GpuCamera cam,uint2 px,Surface s,float depth) {
    uint2 size=cam.screen_and_counts.xy;
    float amplitude=PROBE_SPACING*lerp(1.,0.5,saturate((depth-5.)/5.));
    float2 jitter=blueSample(pc.noise,px,cam.screen_and_counts.w)*2.-1.;
    float2 xy=clamp(float2(px)+jitter*amplitude,0.,float2(size-1));
    float3 point;
    if(reconstructWorldPosFromVis64(cam,pc.vis,uint2(xy),size,point) &&
        exp2(-1000000.*planeErrorSquared(point-s.p,s.n,depth))>0.01)return xy;
    return float2(px);
}

bool pickGatherProbe(GpuCamera cam,uint2 px,Surface s,float depth,out uint index) {
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    uint frame=cam.screen_and_counts.w;
    float2 xy=jitteredLookup(cam,px,s,depth);
    ProbeFootprint q=probeFootprint(xy,grid,frame);
    bool foliage=s.shading==SHADING_FOLIAGE;
    Probe* probes=(Probe*)pc.probes;
    uint4 slots;
    float4 primary,fallback;
    [unroll]for(uint k=0;k<4;k++) {
        uint tile=q.tile(k,grid);
        uint slot=tile;
        float2 w=q.weight(k)*planeWeights(s.p,s.n,depth,foliage,probes[tile]);
        if(w.x<MIN_PROBE_WEIGHT) {
            uint2 span=adaptiveMap(pc.probes,grid)[tile];
            [loop]for(uint j=0;j<span.y;j++) {
                Probe p=probes[span.x+j];
                float2 candidate=adaptiveTent(xy,p,size.x)*planeWeights(s.p,s.n,depth,foliage,p);
                if(candidate.x>w.x) {
                    slot=span.x+j;
                    w=candidate;
                }
            }
        }
        slots[k]=slot;
        primary[k]=w.x;
        fallback[k]=w.y;
    }
    float4 weights=dot(primary,1.)>=MIN_PROBE_WEIGHT?primary:fallback;
    index=slots[chooseProbe(weights,blueScalar(pc.noise,px,frame))];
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
    uint index;
    bool covered=pickGatherProbe(cam,id.xy,s,depth,index);
    float3 value=0;
    float2 guide=0;
    if(covered) {
        // The atlas already stores E/pi. The back hemisphere uses the
        // same thin-leaf transmission tint as direct lighting.
        value=readIrradiance(pc.scratch,index,irradianceLookup(s.n));
        if(s.shading==SHADING_FOLIAGE) {
            value+=leafTransmissionTint(s.base)*readIrradiance(pc.scratch,index,irradianceLookup(-s.n));
        }
        guide=((Probe*)pc.probes)[index].guide;
    }
    accumulateCounter(viewFeedback(cam),FB_GI_GAPS,uint(!covered));
    // A large projected footprint can miss all probes on a narrow patch.
    // Only restore a validated receiver observation from the surface cache.
    if(!covered && pc.cache!=0 && !movingReceiver(cam,s.p,id.xy,motion)) {
        RadianceRecord sample;
        if(readCache(cam,pc.cache,describe(cam,s),sample) && sample.samples>=2u &&
            cam.screen_and_counts.w-sample.frame<=5u) {
            value=unpackRadiance(sample.incoming);
            covered=true;
            incrementCounter(viewFeedback(cam),FB_GI_SURFACE_RESCUE);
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
