#include "world_lights.slang"
#include "light_visibility.slang"
#include "sampling/metrics.slang"
#include "sampling/reservoir.slang"

// The grid has already selected a uniform subset of the tail. Apply its
// inverse inclusion probability once, outside the perceptual target. The
// estimator reconstructs the linear sum using the selected light's target.
struct HitEmitter {
    uint id;
    float3 energy;
};
float3 localHitLighting<let resample:bool>(GpuCamera cam,uint64_t tlas,uint64_t table,
        float3 p,float3 ng,float3 n,float3 diffuse,uint path) {
    int3 cell=int3(floor((p-gridOrigin(cam))/float(WORLD_LIGHT_CELL)));
    if(any(cell<0) || any(cell>=WORLD_GRID))return 0;
    uint offset=worldCellIndex(cell);
    uint* grid=(uint*)cam.world_light_grid;
    uint tail=grid[offset+WORLD_LIGHT_STRIDE-1u];
    uint count=WORLD_LIGHT_ANCHORS+min(tail,WORLD_LIGHT_TAIL);
    bool shadows=(cam.camera_flags&CAMERA_FLAG_LOCAL_SHADOW)!=0;
    uint seed=cam.screen_and_counts.w^mixBits(resample?path:offset);
    GpuLight* lights=(GpuLight*)cam.world_lights;
    Reservoir<HitEmitter> pick=(Reservoir<HitEmitter>)0;
    uint candidates=0;
    float3 result=0;
    [loop]for(uint i=0;i<count;i++) {
        uint key=grid[offset+i]&4095u;
        if(key==0)break;
        ++candidates;
        GpuLight l=lights[key-1];
        uint kind=uint(l.dir_and_type.w+0.5);
        float3 d=localLightVector(l,kind,p);
        float d2=dot(d,d);
        if(d2<1e-6 || d2>=l.pos_and_range.w*l.pos_and_range.w)continue;
        float3 toward=d*rsqrt(d2);
        float k=saturate(dot(n,toward))*localAttenuation(l,kind,d2)*lightAngularWeight(l,kind,toward);
        if(k<=0)continue;
        float inv=i<WORLD_LIGHT_ANCHORS?1:tailWeight(tail);
        float3 irradiance=l.color_and_power.rgb*(l.color_and_power.w*k*localBeamVisibility(cam,p,d));
        if(!resample || !requiresVisibility(l,shadows)) {
            result+=irradiance*(inv*localVisibility(cam,tlas,table,0,shadows,l,p,ng,seed));
            continue;
        }
        float mass=logImportance(lightLuma(irradiance));
        if(mass<=0)continue;
        HitEmitter candidate={key-1,irradiance};
        pick.includeCandidate(candidate,mass,inv,unitSample(seed^mixBits(i+1u)));
    }
    if(resample) {
        if(pick.valid()) {
            GpuLight l=lights[pick.selected.id];
            float visible=localVisibility(cam,tlas,table,0,true,l,p,ng,seed^0xc899902du);
            result+=pick.selected.energy*(visible*pick.enumeratedWeight());
        }
        uint64_t feedback=viewFeedback(cam);
        incrementCounter(feedback,FB_HIT_RECEIVERS);
        accumulateCounter(feedback,FB_HIT_CANDIDATES,candidates);
        accumulateCounter(feedback,FB_HIT_OVERFLOW,tail>WORLD_LIGHT_TAIL?1u:0u);
        accumulateCounter(feedback,FB_HIT_ELIGIBLE,uint(pick.count));
        accumulateCounter(feedback,FB_HIT_SELECTED,pick.valid()?1u:0u);
    }
    return diffuse*result/3.14159265;
}

// The directional key is independent of the local-light budget. Reflection
// and transmission may have no temporal support, so evaluate their full set.
float3 diffuseHitLighting<let resample:bool>(GpuCamera cam,uint64_t tlas,uint64_t table,
        float3 p,float3 ng,float3 n,float3 diffuse,float3 emission,uint path) {
    if(!any(diffuse>0))return emission;
    float3 direct=emission;
    uint key=weather(cam).key_light;
    if(key<cam.screen_and_counts.z) {
        float3 sun=cam.shadow_direction_radius.xyz;
        float cosine=saturate(dot(n,sun));
        bool cast=key==cam.primary_shadow_light_idx && (cam.camera_flags&CAMERA_FLAG_SUN_SHADOW)!=0;
        if(cosine>0 && (!cast || !shadowRay(cam,tlas,table,offsetSurface(p,ng,sun),sun,10000.0)))
            direct+=diffuse*(cosine/3.14159265)*keyIlluminance(cam,p);
    }
    return direct+localHitLighting<resample>(cam,tlas,table,p,ng,n,diffuse,path);
}
