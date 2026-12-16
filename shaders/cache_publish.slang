import common;
#include "light_sampling.slang"
#include "world_cache.slang"

struct Publish {
    uint64_t camera,previous,current,claims,candidates,feedback;
};
[[vk::push_constant]] ConstantBuffer<Publish> pc;

[shader("compute")]
[numthreads(128,1,1)]
void cs_main(uint3 id:SV_DispatchThreadID) {
    uint i=id.x;
    if(i>=RADIANCE_SLOTS)return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    if(i==0) *((uint4*)pc.current)=cacheStamp(cam);
    uint winner=((uint*)pc.claims)[i]&0xffffffu;
    bool valid=validCache(cam,pc.previous);
    RadianceRecord old=(RadianceRecord)0;
    if(valid)old=lightRecords(pc.previous)[i];
    valid=valid && alive(cam,old);
    if(winner==0) {
        if(valid)surfaceRecords(pc.current)[i]=surfaceRecords(pc.previous)[i];
        lightRecords(pc.current)[i]=valid?old:(RadianceRecord)0;
        return;
    }
    Observation sample=((Observation*)pc.candidates)[winner-1u];
    RadianceRecord l=sample.light;
    if(valid && l.lifetime>1 && old.lifetime>1 && old.lights==l.lights &&
       sameSurface(cam,sample.surface,surfaceRecords(pc.previous)[i])) {
        uint weight=min(old.samples,12u);
        float a=float(weight)/float(l.samples+weight);
        l.incoming=packRadiance(lerp(unpackRadiance(l.incoming),unpackRadiance(old.incoming),a));
        l.moment=asuint(lerp(asfloat(l.moment),asfloat(old.moment),a));
        // Diffuse irradiance is view independent. A glossy sample is not.
        float alignment=dot(cacheNormal(old.direction),cacheNormal(l.direction));
        float response=smoothstep(0.91,0.995,alignment)*min(a,0.65);
        l.outgoing=packRadiance(lerp(unpackRadiance(l.outgoing),unpackRadiance(old.outgoing),response));
        l.samples+=weight;
    }
    surfaceRecords(pc.current)[i]=sample.surface;
    lightRecords(pc.current)[i]=l;
    countCache(pc.feedback,FB_CACHE_STORED);
}
