// Common local emitter sample. World distances and emitter dimensions are in
// metres. The estimator budget never selects a visibility implementation.
bool requiresVisibility(GpuLight light,bool enabled) {
    return enabled && (uint(light.shape_params.w)&2u)!=0;
}
struct VisibilityQuery {
    float3 origin, direction;
    float distance, cone;
};
#include "sampling/emitter.slang"

VisibilityQuery lightQuery(GpuLight light,float3 p,float3 n,float2 sampleUV){
    VisibilityQuery q;
    float radius;
    float3 d=sampleEmitter(light,p,sampleUV,radius);
    q.origin=p+n*(dot(n,d)>=0?0.001:-0.001);
    float distance=length(d);
    q.distance=distance;
    q.direction=d/max(distance,1e-6);
    q.cone=radius/max(distance,0.001);
    return q;
}
float localVisibility(GpuCamera cam,uint64_t tlas,uint64_t table,uint64_t vis,
                      bool enabled,GpuLight light,float3 p,float3 n,float2 sampleUV) {
    if(!requiresVisibility(light,enabled))return 1;
    VisibilityQuery q=lightQuery(light,p,n,sampleUV);
    if(q.distance<=0.01) return 1;
#ifdef USE_RAY_QUERY
    return shadowRay(cam,tlas,table,q.origin,q.direction,q.distance,0.01)?0:1;
#else
    float3 hit;
    // Limit the unsupported part of the ray on raster-only devices.
    float reach=min(q.distance,1.2);
    uint steps=uint(lerp(8.0,5.0,saturate(q.cone*4.0)));
    return traceDepth(cam,vis,q.origin,q.direction,reach,steps,hit)?0:1;
#endif
}

// A secondary ray has no persistent screen tile. Derive dimensions from
// the path seed, keeping them independent for different light identities.
float localVisibility(GpuCamera cam,uint64_t tlas,uint64_t table,uint64_t vis,
                      bool enabled,GpuLight light,float3 p,float3 n,uint seed) {
    seed^=lightKey(light);
    uint dimension=uint(light.dir_and_type.w+0.5)==3u?0xcb4ab12du:0x2858a12du;
    float2 u=float2(unitSample(seed),unitSample(seed^dimension));
    return localVisibility(cam,tlas,table,vis,enabled,light,p,n,u);
}

// Hardware-opaque shadow ray for secondary/indirect hit lighting (GI, RadianceCache,
// WorldCache, Reflections). Primary direct lighting still uses alpha-tested `localVisibility`.
float indirectLocalVisibility(GpuCamera cam,uint64_t tlas,bool enabled,GpuLight light,
                              float3 p,float3 n,float2 sampleUV) {
    if(!requiresVisibility(light,enabled))return 1;
    VisibilityQuery q=lightQuery(light,p,n,sampleUV);
    if(q.distance<=0.01) return 1;
#ifdef USE_RAY_QUERY
    return indirectShadowRay(cam,tlas,q.origin,q.direction,q.distance,0.01)?0:1;
#else
    return 1;
#endif
}

float indirectLocalVisibility(GpuCamera cam,uint64_t tlas,bool enabled,GpuLight light,
                              float3 p,float3 n,uint seed) {
    seed^=lightKey(light);
    uint dimension=uint(light.dir_and_type.w+0.5)==3u?0xcb4ab12du:0x2858a12du;
    float2 u=float2(unitSample(seed),unitSample(seed^dimension));
    return indirectLocalVisibility(cam,tlas,enabled,light,p,n,u);
}
