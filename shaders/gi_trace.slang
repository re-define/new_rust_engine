// The ambient pass integrates primary sky. Both dispatches here transport
// only bounce lighting, in scene-linear units. A first ray either finishes
// immediately or produces exactly one continuation for the same output.
struct BounceJob {
    float3 origin;
    uint slot;
    uint direction;
    uint throughput;
};

#ifdef GI_WAVEFRONT_TRACE
struct GiShadeJob {
    float3 p;
    uint output;
    uint ng;
    uint path;
    uint n;
    uint weight;
    uint diffuse;
    uint emission;
};

GiShadeJob* giShadeJobs(uint64_t queue) {
    static_assert(sizeof(GiShadeJob) == STRIDE_GI_SHADE_JOB,
        "GiShadeJob stride differs from host allocation");
    return (GiShadeJob*)(queue + 16);
}
#endif

BounceJob* bounceJobs(uint64_t queue) {
    static_assert(sizeof(BounceJob)==STRIDE_BOUNCE_JOB, "BounceJob stride differs from host allocation");
    return (BounceJob*)(queue+16);
}

void enqueueBounce(float3 origin,float3 direction,float3 weight,uint slot) {
    uint* queue=(uint*)pc.scratch;
    BounceJob job;
    job.origin=origin;
    job.slot=slot;
    job.direction=packDirection16(direction);
    job.throughput=packRadiance(weight);
    bounceJobs(pc.scratch)[appendJob64(queue)]=job;
}

struct GatherRay {
    float3 point,origin,direction;
    uint output;
    float area;
    float depth,speed;
    bool skipScreen;
    float3 weight;
    bool hasFar;
};

GatherRay loadRay(GpuCamera cam,uint index,bool continuation) {
    GatherRay ray=(GatherRay)0;
    if(continuation) {
        BounceJob job=bounceJobs(pc.scratch)[index];
        ray.output=job.slot;
        ray.point=job.origin;
        ray.origin=job.origin;
        ray.direction=unpackDirection16(job.direction);
        ray.weight=unpackRadiance(job.throughput);
    } else {
        uint3 job=decodeJob(((uint*)pc.work)[4+index]);
        Probe p=((Probe*)pc.probes)[job.x];
        uint2 grid=probeGrid(cam.screen_and_counts.xy);
        float2 phase=probePhase(cam,p,grid,pc.noise);
        ray.output=index;
        ray.direction=probeRay(job.y,job.z,phase);
        ray.point=p.position;
        ray.depth=p.depth;
        ray.speed=probeSpeed(p);
        ray.skipScreen=foliageProbe(p) && dot(ray.direction,p.normal)<0;
        ray.origin=offsetSurface(ray.point,p.normal,ray.skipScreen?ray.direction:p.normal);
        ray.area=cellArea(job.z);
        ray.weight=1;
        ray.hasFar=(p.flagsAndSpeed&PROBE_HAS_FAR)!=0;
    }
    return ray;
}

float3 gatherRay(GpuCamera cam,GatherRay ray,bool continuation,out uint source,out float hitDepth) {
    source=FB_GI_ENVIRONMENT;
    hitDepth=RC_EXTENT;
    Surface target=(Surface)0;
    float3 direct=0;
    float3 origin=ray.origin;
    float3 dir=ray.direction;
    uint64_t feedback=viewFeedback(cam);
    float limit=continuation?64.0:RC_EXTENT;
#ifdef USE_RAY_QUERY
    RcRegion region=(RcRegion)0;
    bool farField=ray.hasFar && rcRegion(cam,ray.point,region);
    if(farField)limit=rcNearEnd(region.level);
#endif
    // Only a primary gather ray starts at a validated screen receiver.
    float freeDist=0.0;
    bool tryScreen=!continuation && !ray.skipScreen && (cam.camera_flags&CAMERA_FLAG_HARDWARE_TRACE)==0;
    bool screen=tryScreen && screenRay(cam,origin,dir,limit,target,direct,freeDist);
    if(continuation)incrementCounter(feedback,FB_GI_BOUNCES);
    else accumulateCounter(feedback,FB_GI_SCREEN_FIRST,uint(screen));
    if(!screen) {
#ifdef USE_RAY_QUERY
        incrementCounter(feedback,continuation?FB_GI_HW_BOUNCE:FB_GI_HW_FIRST);
        RayHit hit;
        float hwStart=tryScreen ? max(0.008,min(freeDist-0.10,limit-0.01)) : 0.008;
        bool found=closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,dir,hwStart,limit,PROBE_CONE,hit);
        if(!found && farField) {
            FarLighting far;
            if(rcInterpolate(cam,pc.directional,region,ray.point,dir,limit,RC_EXTENT,false,far)) {
                source=FB_GI_RADIANCE;
                if(far.hitWeight<=0)return 0;
                hitDepth=far.distance;
                return far.radiance;
            }
            incrementCounter(feedback,FB_GI_HW_RESUME);
            found=closestSurfaceFrom(cam,pc.bindings,pc.tlas,origin,dir,limit,RC_EXTENT,PROBE_CONE,hit);
        }
        if(!found || !decodeHit(cam,hit,origin,dir,target,screen,direct))return 0;
        if(!continuation && screen)incrementCounter(feedback,FB_GI_HW_REPROJECT);
#else
        return 0;
#endif
    }
    bool moving=movingPath(ray.speed,target.speed,ray.depth);
    hitDepth=length(target.p-ray.point)*(moving?-1:1);
    uint job=((uint*)pc.work)[4+ray.output];
    SampleSequence filter={cam.screen_and_counts.w,mixBits(job^0x317b94d9u)};
    RadianceRecord l=(RadianceRecord)0;
    bool cached=pc.cache!=0 && !target.moving && any(target.diffuse>0) &&
        readFilteredCache(cam,pc.cache,describe(cam,target),l,filter.sobol(0));
    source=screen?FB_GI_SCREEN:(cached?FB_GI_SURFACE:FB_GI_SHADED);
    if(cached) {
        float3 outgoing=screen?direct+target.diffuse*unpackRadiance(l.incoming)
                              :unpackRadiance(l.outgoing);
        incrementCounter(viewFeedback(cam),FB_GI_REUSE);
        return outgoing;
    }
    // Atomic compaction can reorder workgroups. Use the packed probe,
    // direction and child for both shading and continuation, never the
    // physical queue offset. The bounce points back to this original job.
#ifdef USE_RAY_QUERY
    if(!continuation && any(target.diffuse>0)) {
        uint seed=mixBits(job^mixBits(cam.screen_and_counts.w));
        // Unbiased Russian Roulette on 2nd-bounce throughput skips dark/negligible bounces.
        float rr=clamp(max(target.diffuse.r,max(target.diffuse.g,target.diffuse.b)),0.0,0.75);
        if(rr>0.02 && unitSample(seed^0x9e3779b9u)<rr) {
            float3 next=cosineDirection(target.n,seed^0x5763b91du);
            enqueueBounce(offsetSurface(target.p,target.ng,next),next,target.diffuse/rr,ray.output);
        }
    }
    if(!screen) {
        if(!any(target.diffuse>0)) {
            direct=target.emission;
        } else {
            uint path=job^(continuation?0x5be0cd19u:0u);
#ifdef GI_WAVEFRONT_TRACE
            GiShadeJob sjob;
            sjob.p=target.p;
            sjob.output=ray.output|(continuation?0x80000000u:0u);
            sjob.ng=packDirection16(target.ng);
            sjob.path=path;
            sjob.n=packDirection16(target.n);
            sjob.weight=continuation?packRadiance(ray.weight):0u;
            sjob.diffuse=packRadiance(target.diffuse);
            sjob.emission=packRadiance(target.emission);
            giShadeJobs(pc.historyDst)[appendJob64((uint*)pc.historyDst)]=sjob;
            direct=0;
#else
            direct=diffuseHitLighting<true,true>(cam,pc.tlas,pc.bindings,
                target.p,target.ng,target.n,target.diffuse,target.emission,path);
#endif
        }
    }
#endif
    return direct;
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_trace(uint3 id:SV_DispatchThreadID) {
    bool continuation=pc.phase==1;
    uint index=linearThread64(id);
    if(index>=((uint*)(continuation?pc.scratch:pc.work))[3])return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    GatherRay ray=loadRay(cam,index,continuation);
    uint source;
    float distance;
    float3 value=gatherRay(cam,ray,continuation,source,distance);
    uint2* samples=(uint2*)pc.rayLights;
    if(continuation) {
        float3 first=unpackRadiance(samples[ray.output].x);
        samples[ray.output].x=packRadiance(first+ray.weight*value);
        return;
    }
    samples[index]=uint2(packRadiance(value),packPair(float2(ray.area,distance)));
    uint64_t fb=viewFeedback(cam);
    incrementCounter(fb,FB_GI_RAYS);
    accumulateCounter(fb,FB_GI_RADIANCE,source==FB_GI_RADIANCE?1u:0u);
    accumulateCounter(fb,FB_GI_SCREEN,source==FB_GI_SCREEN?1u:0u);
    accumulateCounter(fb,FB_GI_SURFACE,source==FB_GI_SURFACE?1u:0u);
    accumulateCounter(fb,FB_GI_SHADED,source==FB_GI_SHADED?1u:0u);
    accumulateCounter(fb,FB_GI_ENVIRONMENT,source==FB_GI_ENVIRONMENT?1u:0u);
}
