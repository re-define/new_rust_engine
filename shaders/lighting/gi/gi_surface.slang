#include "sampling/validation.slang"
#include "lighting/gi/gi_receiver.slang"

// Recover displacement in a common camera-relative world space. Neither
// raster jitter nor camera travel should shorten a static probe's history.
float worldStep(GpuCamera cam,float3 p,uint2 pixel,float4 motion) {
    if(motion.z<=0 || (cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0)return 0;
    float2 prev=previousPixel(cam,float2(pixel),motion);
    return min(65504.,length(p-previousPosition(cam,prev,motion.z)));
}
float3 screenDirect(GpuCamera cam,uint2 px) {
    return unpackRadiance(((uint*)pc.exitance)[px.y*cam.screen_and_counts.x+px.x]);
}
bool screenSurface(GpuCamera cam,float3 p,float3 dir,out Surface s,out float3 light) {
    s=(Surface)0;
    light=0;
    uint2 px;
    if(!projectPixel(cam,p,px) || !loadSurface(cam,px,s) || dot(s.n,dir)>=-0.025)return false;
    float tolerance=max(0.025,1.75*length(p)/cam.screen_and_counts.y);
    float3 error=p-s.p;
    if(dot(error,error)>tolerance*tolerance || abs(dot(error,s.n))>0.6*tolerance)return false;
    float4 motion=gTextures[pc.motion].Load(int3(px,0));
    s.moving=movingReceiver(cam,s.p,px,motion);
    s.speed=worldStep(cam,s.p,px,motion);
    light=screenDirect(cam,px);
    return true;
}
#ifndef GI_DECODE_ONLY
#include "raytracing/screen_depth_trace.slang"

// The gather rejects uncertain silhouettes and foliage before consulting
// the current frame's diffuse exitance. A rejected hit remains a HW query,
// resuming past `freeDistance` so empty near space is not re-traversed.
bool screenRay(GpuCamera cam,float3 origin,float3 dir,float extent,out Surface s,out float3 light,out float freeDistance) {
    s=(Surface)0;
    light=0;
    ScreenSegment trace=traceVisibleDepth<false,4>(cam,pc.vis,origin,dir,extent,0.02);
    freeDistance=trace.freeDistance;
    if(!trace.hit || !screenSurface(cam,origin+dir*trace.distance,dir,s,light))return false;
    return s.shading!=SHADING_FOLIAGE;
}
bool screenRay(GpuCamera cam,float3 origin,float3 dir,float extent,out Surface s,out float3 light) {
    float unusedFree;
    return screenRay(cam,origin,dir,extent,s,light,unusedFree);
}
#endif

#ifdef USE_RAY_QUERY
bool decodeHit(GpuCamera cam,RayHit hit,float3 origin,float3 dir,
               out Surface s,out bool screen,out float3 light) {
    float3 p=origin+dir*hit.t;
    screen=screenSurface(cam,p,dir,s,light);
    if(screen && matchesRayMaterial(pc.bindings,hit,s.material))return true;
    screen=false;
    light=0;
    SurfaceData surface;
    s=(Surface)0;
    // Dynamic surfaces never enter World Cache. The screen-probe fast
    // response, however, needs measured motion even on skinned meshes.
    if(!hitSurfaceMotion(cam,pc.bindings,hit,p,dir,surface,s.speed,s.moving))return false;
    s.p=p;
    s.n=surface.n;
    s.ng=surface.ng;
    s.diffuse=diffuseResponse(surface);
    s.emission=surface.emission;
    s.material=surface.material;
    s.revision=((GpuMaterial*)cam.cull_materials_bda)[surface.material].revision;
    return true;
}
#endif
