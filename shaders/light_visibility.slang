// Common local emitter sample. World distances and emitter dimensions are in
// metres. The estimator budget never selects a visibility implementation.
struct VisibilityQuery {
    float3 origin, direction;
    float distance, cone;
    uint lightKey;
};
uint lightKey(GpuLight l) {
    return uint(l.shape_params.w) >> 2;
}
float3 sampleEmitter(GpuLight light,float3 p,float2 sampleUV,out float radius) {
    uint kind=uint(light.dir_and_type.w+0.5);
    float3 delta=localLightVector(light,kind,p);
    float distance=length(delta);
    radius=min(max(light.shape_params.x,0),distance*0.35);
    if(distance<0.001) return delta;
    float3 axis=light.dir_and_type.xyz;
    if(kind==3u || kind==4u){
        if(kind==4u) return delta + diskDirection(axis,sampleUV)*radius;
        float3 u=normalize(cross(axis,abs(axis.y)<0.99?float3(0,1,0):float3(1,0,0)));
        float3 v=cross(axis,u);
        float2 dims=max(0.0,light.shape_params.xy);
        radius=length(dims)*0.5;
        return delta+u*((sampleUV.x-0.5)*dims.x)+v*((sampleUV.y-0.5)*dims.y);
    }
    return delta + diskDirection(delta/distance,sampleUV)*radius;
}
VisibilityQuery lightQuery(GpuLight light,float3 p,float3 n,float2 sampleUV){
    VisibilityQuery q;
    q.lightKey=lightKey(light);
    float radius;
    float3 d=sampleEmitter(light,p,sampleUV,radius);
    q.origin=offsetSurface(p,n,d);
    d+=p-q.origin;
    float distance=length(d);
    q.distance=max(0.0,distance-0.03);
    q.direction=d/max(distance,1e-6);
    q.cone=radius/max(distance,0.001);
    return q;
}
float localVisibility(GpuCamera cam,uint64_t tlas,uint64_t table,uint64_t vis,
                      bool enabled,GpuLight light,float3 p,float3 n,float2 sampleUV) {
    if (!enabled || (uint(light.shape_params.w)&2u)==0) return 1;
    VisibilityQuery q=lightQuery(light,p,n,sampleUV);
    if(q.distance<0.02) return 1;
#ifdef USE_RAY_QUERY
    return shadowRay(cam,tlas,table,q.origin,q.direction,q.distance)?0:1;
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
