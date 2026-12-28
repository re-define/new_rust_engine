#include "lighting/world_cache/world_lights.slang"
#include "lighting/world_cache/world_path.slang"
#include "lighting/direct/light_visibility.slang"
#include "sampling/metrics.slang"
#include "sampling/reservoir.slang"

// The grid has already selected a uniform subset of the tail. Apply its
// inverse inclusion probability once, outside the perceptual target. The
// estimator reconstructs the linear sum using the selected light's target.
struct HitEmitter {
    uint id;
    float3 energy;
};
float3 localHitLighting<let resample:bool,let combined:bool>(GpuCamera cam,uint64_t tlas,uint64_t table,
        float3 p,float3 ng,float3 n,float3 diffuse,uint path) {
    int3 cell=int3(floor((p-gridOrigin(cam))/float(WORLD_LIGHT_CELL)));
    bool inside=all(cell>=0) && all(cell<WORLD_GRID);
    if(!inside && !combined)return 0;
    uint offset=worldCellIndex(clamp(cell,0,WORLD_GRID-1));
    uint* grid=(uint*)cam.world_light_grid;
    uint tail=grid[offset+WORLD_LIGHT_STRIDE-1u];
    uint count=WORLD_LIGHT_ANCHORS+min(tail,WORLD_LIGHT_TAIL);
    if(combined && !inside) {tail=0;count=0;}
    bool shadows=(cam.camera_flags&CAMERA_FLAG_LOCAL_SHADOW)!=0;
    uint seed=cam.screen_and_counts.w^mixBits(resample?path:offset);
    float lightPhase=0;
    float2 area=0;
    if(combined) {
        uint2 coord=worldVertexCoord(cam.screen_and_counts.xy,path);
        uint frame=cam.screen_and_counts.w;
        lightPhase=pcg32(worldDimension(coord,frame,0,WORLD_SELECT_LIGHT)).x;
        area=pcg16(worldDimension(coord,frame,0,WORLD_AREA_SAMPLE)).xy;
    }
    GpuLight* lights=(GpuLight*)cam.world_lights;
    Reservoir<HitEmitter> pick=(Reservoir<HitEmitter>)0;
    uint candidates=0,shadowCandidates=0;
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
        float3 irradiance=l.color_and_power.rgb*(l.color_and_power.w*k);
        if(!resample || (!combined && !requiresVisibility(l,shadows))) {
            result+=irradiance*(inv*indirectLocalVisibility(cam,tlas,shadows,l,p,ng,seed));
            continue;
        }
        float mass=combined?lightLuma(irradiance):logImportance(lightLuma(irradiance));
        if(mass<=0)continue;
        shadowCandidates+=uint(requiresVisibility(l,shadows));
        HitEmitter candidate={key-1,irradiance};
        if(combined)pick.includeRemapped(candidate,mass,inv,lightPhase);
        else pick.includeCandidate(candidate,mass,inv,unitSample(seed^mixBits(i+1u)));
    }
    if(resample) {
        uint sunId=weather(cam).key_light;
        float3 sun=cam.shadow_direction_radius.xyz;
        if(combined && sunId<cam.screen_and_counts.z) {
            float sunCos=saturate(dot(n,sun));
            if(sunCos>0.0) {
                float3 energy=keyIlluminance(cam,p)*sunCos;
                HitEmitter sky={~0u,energy};
                pick.includeRemapped(sky,lightLuma(energy),1,lightPhase);
            }
        }
        bool shadowSelected=false;
        if(pick.valid()) {
            float visible=1;
            if(combined && pick.selected.id==~0u) {
                if(sunId==cam.primary_shadow_light_idx && (cam.camera_flags&CAMERA_FLAG_SUN_SHADOW)!=0) {
                    float3 d=normalize(sun+cam.shadow_direction_radius.w*diskDirection(sun,area));
                    visible=indirectShadowRay(cam,tlas,offsetSurface(p,ng,d),d,float(GI_TRACE_METRES))?0:1;
                }
            } else {
                GpuLight l=lights[pick.selected.id];
                shadowSelected=requiresVisibility(l,shadows);
                if(combined)visible=indirectLocalVisibility(cam,tlas,shadows,l,p,ng,area);
                else visible=indirectLocalVisibility(cam,tlas,shadows,l,p,ng,seed^0xc899902du);
            }
            result+=pick.selected.energy*(visible*pick.enumeratedWeight());
        }
        uint64_t feedback=viewFeedback(cam);
        incrementCounter(feedback,FB_HIT_RECEIVERS);
        accumulateCounter(feedback,FB_HIT_CANDIDATES,candidates);
        accumulateCounter(feedback,FB_HIT_OVERFLOW,tail>WORLD_LIGHT_TAIL?1u:0u);
        accumulateCounter(feedback,FB_HIT_ELIGIBLE,shadowCandidates);
        accumulateCounter(feedback,FB_HIT_SELECTED,uint(shadowSelected));
    }
    return diffuse*result/3.14159265;
}

// Cache vertices draw one joint light sample. A screen-gather miss keeps
// the key independent; reflection and transmission enumerate the full set.
float3 diffuseHitLighting<let resample:bool,let combined:bool=false>(GpuCamera cam,uint64_t tlas,uint64_t table,
        float3 p,float3 ng,float3 n,float3 diffuse,float3 emission,uint path) {
    if(!any(diffuse>0))return emission;
    float3 direct=emission;
    uint key=weather(cam).key_light;
    if(!combined && key<cam.screen_and_counts.z) {
        float3 sun=cam.shadow_direction_radius.xyz;
        float cosine=saturate(dot(n,sun));
        bool cast=key==cam.primary_shadow_light_idx && (cam.camera_flags&CAMERA_FLAG_SUN_SHADOW)!=0;
        if(cosine>0 && (!cast || !indirectShadowRay(cam,tlas,offsetSurface(p,ng,sun),sun,float(GI_TRACE_METRES))))
            direct+=diffuse*(cosine/3.14159265)*keyIlluminance(cam,p);
    }
    return direct+localHitLighting<resample,combined>(cam,tlas,table,p,ng,n,diffuse,path);
}
