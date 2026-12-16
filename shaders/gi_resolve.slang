// 16 bytes per pixel. RG/B and E[L²], linear Z, 11-bit surface signature,
// 5-bit age (zero is invalid), 9+9-bit oct normal, 14-bit lighting revision.
uint4 encodePixel(float4 value, float depth, float tag, uint age, float3 n,uint lights) {
    if (depth > 65504 || tag == 0 || any(!isfinite(value))) return 0;
    uint flags = packGuide(depth,tag,age);
    return uint4(packPair(value.xy),packPair(value.zw),flags,historyNormal(n,lights));
}

float4 accumulate(GpuCamera cam, uint2 px, float3 n, float4 motion, float4 current,uint lights,
                  bool covered, float change, out uint age) {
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
    old=lerp(current,old,trust);
    float limit = lerp(24.0,8.0,saturate(length(motion.xy*extent)/24.0));
    // Shorten only inconsistent irradiance when cones have changed.
    // An empty history or uniform illumination cannot create a response.
    limit=lerp(limit,3.0,change*smoothstep(0.04,0.25,delta));
    age = uint(min(limit,1 + round(frames/weight * saturate(weight*2) * trust)));
    return lerp(old,current,1.0/age);
}

// An 8x8 workgroup fits inside a single 16x16 probe tile. Fetch its 3x3 support once for all 64 pixels.
static const uint NEIGHBORS=27;
groupshared Probe neighborhood[NEIGHBORS];
groupshared float2 samplePixel[NEIGHBORS],sampleGuide[NEIGHBORS];
groupshared uint liveProbes;

[shader("compute")]
[numthreads(8,8,1)]
void cs_resolve(uint3 id:SV_DispatchThreadID, uint lane:SV_GroupIndex) {
    GpuCamera cam = *(GpuCamera*)pc.camera;
    uint2 extent = cam.screen_and_counts.xy;
    uint2 grid = probeGrid(extent);
    if(all(id.xy==0) && pc.history!=0) {
        stampPixels(cam,pc.historyDst,traceMode(cam));
    }
    if(lane==0)liveProbes=0;
    GroupMemoryBarrierWithGroupSync();
    uint present=0;
    if (lane < NEIGHBORS) {
        int2 xy = int2(id.xy/PROBE_SPACING) + int2((lane/3)%3,lane/9)-1;
        Probe p = (Probe)0;
        sampleGuide[lane]=0;
        if (all(xy>=0) && all(xy<int2(grid))) {
            uint tile=xy.x+xy.y*grid.x;
            uint3 slots=uint3(tile,adaptiveMap(pc.probes,grid)[tile]);
            uint probe=slots[lane%3];
            if(probe!=INVALID_PROBE) {
                p=((Probe*)pc.probes)[probe];
                if(p.normal.w>0)sampleGuide[lane]=((float2*)pc.scratch)[probe];
            }
        }
        uint2 pixel=0;
        if(p.normal.w>0 && !projectPixel(cam,p.position.xyz,pixel))p=(Probe)0;
        neighborhood[lane]=p;
        samplePixel[lane]=float2(pixel);
        if(p.normal.w>0)present=1u<<lane;
    }
    uint mask=WaveActiveBitOr(present);
    if(WaveIsFirstLane() && mask!=0)InterlockedOr(liveProbes,mask);
    GroupMemoryBarrierWithGroupSync();
    if (any(id.xy >= extent)) return;
    uint idx = id.x + id.y*extent.x;
    Surface s;
    if (!loadSurface(cam,id.xy,s) || !any(s.diffuse > 0)) {
        if (pc.history != 0) ((uint4*)pc.historyDst)[idx] = 0;
        if(pc.rayLights!=0)((uint*)pc.rayLights)[idx]=packPair(float2(65504,0));
        return;
    }
    float4 motion = gTextures[pc.motion].Load(int3(id.xy,0));
    float depth = abs(mul(cam.view,float4(s.p,1)).z);
    float width = probeWidth(cam,depth);
    float4 sum = 0;
    float total = 0;
    float2 guide=0;
    [loop]for(uint bits=liveProbes;bits!=0;bits&=bits-1u) {
        uint i=firstbitlow(bits);
        Probe p = neighborhood[i];
        if(p.position.w!=motion.w)continue;
        float2 delta = (samplePixel[i]-float2(id.xy))/float(PROBE_SPACING);
        float w = surfaceWeight(s.p,s.n,motion.w,width,p) * screenSupport(delta);
        sum += p.radiance*w;
        guide+=sampleGuide[i]*w;
        total += w;
    }
    bool covered=total>PROBE_PRIMARY_MIN;
    if(!covered) {
        sum=0; total=0; guide=0;
        [loop]for(uint bits=liveProbes;bits!=0;bits&=bits-1u) {
            uint j=firstbitlow(bits);
            Probe p=neighborhood[j];
            float w=probeFallback(s.p,s.n,depth,width,p);
            if(w<=0)continue;
            float2 delta=(samplePixel[j]-float2(id.xy))/float(PROBE_SPACING);
            w*=screenSupport(delta);
            sum+=w*p.radiance;
            guide+=sampleGuide[j]*w;
            total+=w;
        }
        covered=total>PROBE_FALLBACK_MIN;
    }
    accumulateCounter(viewFeedback(cam),FB_GI_GAPS,covered?0u:1u);
    // A large projected footprint can miss all probes on a narrow patch.
    // Only restore a validated receiver observation from the surface cache.
    if(!covered && pc.cache!=0 && !movingReceiver(cam,s.p,id.xy,motion)) {
        RadianceRecord sample;
        if(readCache(cam,pc.cache,describe(cam,s),sample) && sample.samples>=2u &&
            cam.screen_and_counts.w-sample.frame<=5u) {
            sum=float4(unpackRadiance(sample.incoming),asfloat(sample.moment));
            total=1;
            guide=0;
            covered=true;
            incrementCounter(viewFeedback(cam),FB_GI_SURFACE_RESCUE);
        }
    }
    incrementCounter(viewFeedback(cam),FB_GI_PIXELS);
    float4 value = covered ? sum/max(total,0.005) : float4(0);
    guide=covered?guide/max(total,0.005):float2(0);
    float change=pc.history==2?smoothstep(0.32,0.85,guide.y):0;
    if(pc.rayLights!=0) {
        float distance=guide.x>1.e-5?min(1.0/guide.x,65504.0):65504.0;
        float bias=change*saturate(lightLuma(value.rgb)*2.0);
        ((uint*)pc.rayLights)[idx]=packPair(float2(distance,bias));
    }
    if (pc.history != 0) {
        uint age;
        uint lights=historyLighting(cam,s.p);
        value = accumulate(cam,id.xy,s.n,motion,value,lights,covered,change,age);
        if(!covered && age>0)incrementCounter(viewFeedback(cam),FB_GI_HISTORY_RESCUE);
        ((uint4*)pc.historyDst)[idx] = encodePixel(value,depth,motion.w,age,s.n,lights);
    }
    float4 indirect = gStorageImages[pc.indirect][id.xy];
    indirect.rgb += s.diffuseScale * value.rgb;
    gStorageImages[pc.indirect][id.xy] = indirect;
}
