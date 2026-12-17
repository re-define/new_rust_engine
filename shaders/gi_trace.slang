// The ambient pass integrates primary sky. Both dispatches here transport
// only bounce lighting, in scene-linear units. A first ray either finishes
// immediately or produces exactly one continuation for the same output.
struct BounceJob {
    float3 origin;
    uint slot;
    uint direction;
    uint throughput;
};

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
    float limit=RC_EXTENT;
#ifdef USE_RAY_QUERY
    RcRegion region=(RcRegion)0;
    bool farField=ray.hasFar && rcRegion(cam,ray.point,region);
    if(farField)limit=rcNearEnd(region.level);
#endif
    // Only a primary gather ray starts at a validated screen receiver.
    bool screen=!continuation && !ray.skipScreen && (cam.camera_flags&CAMERA_FLAG_HARDWARE_TRACE)==0 &&
        screenRay(cam,origin,dir,limit,target,direct);
    if(continuation)incrementCounter(feedback,FB_GI_BOUNCES);
    else accumulateCounter(feedback,FB_GI_SCREEN_FIRST,uint(screen));
    if(!screen) {
#ifdef USE_RAY_QUERY
        incrementCounter(feedback,continuation?FB_GI_HW_BOUNCE:FB_GI_HW_FIRST);
        RayHit hit;
        bool found=closestSurface(cam,pc.bindings,pc.tlas,origin,dir,limit,PROBE_CONE,hit);
        if(!found && farField) {
            FarLighting far;
            if(rcInterpolate(cam,pc.directional,region,ray.point,dir,limit,RC_EXTENT,false,far)) {
                source=FB_GI_RADIANCE;
                if(far.hitWeight<=0)return 0;
                hitDepth=far.distance;
                float4 air=secondaryAir(cam,ray.point,ray.point+dir*far.distance);
                return air.rgb*far.hitWeight+far.radiance*air.a;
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
    float4 air=secondaryAir(cam,ray.point,target.p);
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
        return throughAir(air,outgoing);
    }
    // Atomic compaction can reorder workgroups. Use the packed probe,
    // direction and child for both shading and continuation, never the
    // physical queue offset. The bounce points back to this original job.
#ifdef USE_RAY_QUERY
    if(!screen) {
        uint path=job^(continuation?0x5be0cd19u:0u);
        direct=diffuseHitLighting<true>(cam,pc.tlas,pc.bindings,
            target.p,target.ng,target.n,target.diffuse,target.emission,path);
    }
    if(!continuation && any(target.diffuse>0)) {
        uint seed=mixBits(job^mixBits(cam.screen_and_counts.w));
        float3 next=cosineDirection(target.n,seed^0x5763b91du);
        enqueueBounce(offsetSurface(target.p,target.ng,next),next,target.diffuse*air.w,ray.output);
    }
#endif
    return throughAir(air,direct);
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
