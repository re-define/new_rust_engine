#include "sampling/validation.slang"
#include "gi_receiver.slang"

// A screen hit must both cross a visible depth and end on the ray.
// Reprojection after a hardware hit uses the same surface tests.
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
bool crossesDepth(uint2 size,float4 h,out bool behind) {
    behind=false;
    float2 uv=h.xy*(0.5/max(h.w,1e-6))+0.5;
    if(h.w<=0.05 || any(uv<0) || any(uv>=1))return false;
    uint2 px=min(uint2(uv*size),size-1);
    float depth=asfloat(uint(((uint64_t*)pc.vis)[px.y*size.x+px.x]>>32));
    behind=depth*h.w>h.z;
    return true;
}
bool screenRay(GpuCamera cam,float3 origin,float3 dir,float extent,out Surface s,out float3 light) {
    s=(Surface)0;
    light=0;
#ifdef USE_RAY_QUERY
    if((cam.camera_flags&CAMERA_FLAG_HARDWARE_TRACE)!=0)return false;
#endif
    float4 h=mul(cam.view_proj,float4(origin,1));
    if(h.w<=0 || any(abs(h.xy)>h.w))return false;
    float4 delta=mul(cam.view_proj,float4(dir,0));
    bool front=false;
    float low=0;
    uint2 size=cam.screen_and_counts.xy;
    [loop] for(uint j=1;j<=8;j++) {
        float t=min(extent,6.0)*(float(j*j)/64.0);
        bool behind;
        if(!crossesDepth(size,h+t*delta,behind))break;
        if(!behind){ low=t; front=true; continue; }
        if(!front)continue;
        [unroll] for(uint k=0;k<5;k++) {
            float mid=0.5*(low+t);
            crossesDepth(size,h+mid*delta,behind);
            if(behind)t=mid;
            else low=mid;
        }
        return screenSurface(cam,origin+dir*t,dir,s,light);
    }
    return false;
}

#ifdef USE_RAY_QUERY
bool decodeHit(GpuCamera cam,RayHit hit,float3 origin,float3 dir,
               out Surface s,out bool screen,out float3 light) {
    float3 p=origin+dir*hit.t;
    screen=screenSurface(cam,p,dir,s,light);
    if(screen && matchesRayMaterial(pc.bindings,hit,s.material))return true;
    screen=false;
    SurfaceData surface;
    s=(Surface)0;
    // Dynamic surfaces never enter World Cache. The screen-probe fast
    // response, however, needs measured motion even on skinned meshes.
    if(!hitSurfaceMotion(cam,pc.bindings,hit,p,dir,0.07,surface,s.speed,s.moving))return false;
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
