struct Surface {
    float3 p, n, ng, diffuse, emission;
    uint revision;
    float diffuseScale;
    bool moving;
};

bool loadSurface(GpuCamera cam, uint2 px, out Surface s) {
    s = (Surface)0;
    if (!reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,s.p)) return false;
    float rough, alpha, metal;
    bool foliage;
    if (!unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),s.n,rough,foliage,alpha)) return false;
    uint shading;
    float3 color;
    unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px,0)),color,shading,metal);
    s.ng = s.n;
    GpuMaterial m=surfaceMaterial(cam,surfaceKey(cam,px));
    s.revision=m.revision;
    if (shading != SHADING_EMITTER) {
        Lobes l=lobes(m,0);
        s.diffuseScale=(1-metal)*(1-l.transmission)*coatTransmission(l,saturate(dot(s.n,normalize(-s.p))));
        s.diffuse=saturate(color)*s.diffuseScale;
    } else s.emission=color;
    return true;
}

float3 cosineDirection(float3 n, uint seed) {
    float3 disk = sampleDisk(n,seed);
    return disk + n * sqrt(saturate(1-dot(disk,disk)));
}

// Motion includes camera travel. Compare against the previous projection of
// this world point before declaring a static facade or receiver dynamic.
bool movingReceiver(GpuCamera cam, float3 p, uint2 px, float4 motion) {
    if (motion.z<=0) return true;
    float4 h=mul(cam.prev_view_proj,float4(p,1));
    if (h.w<=0 || abs(motion.z-h.w)>max(0.012,0.0015*h.w)) return true;
    float2 size=float2(cam.screen_and_counts.xy);
    float2 ndc=(float2(px)+0.5)*2/size-1+cam.jitter_and_flags.xy;
    float2 residual=((ndc-h.xy/h.w)*0.5-motion.xy)*size;
    return dot(residual,residual)>0.36;
}

SurfaceRecord describe(GpuCamera cam,Surface s) {
    return makeSurface(cam,s.p,s.ng,s.revision,s.diffuse,s.emission);
}

// A screen hit must both cross a visible depth and end on the ray.
// Reprojection after a hardware hit uses the same surface tests.
float3 screenDirect(Surface s,uint2 px) {
    if(any(s.emission>0))return s.emission;
    float3 lit=gTextures[pc.direct].Load(int3(px,0)).rgb;
    // A camera-facing highlight on a mirror is not diffuse exitance.
    return lit*smoothstep(0.0,0.12,s.diffuseScale);
}
bool screenSurface(GpuCamera cam,float3 p,float3 dir,out Surface s,out float3 light) {
    s=(Surface)0;
    light=0;
    uint2 px;
    if(!projectPixel(cam,p,px) || !loadSurface(cam,px,s) || dot(s.n,dir)>=-0.025)return false;
    float tolerance=max(0.025,1.75*length(p)/cam.screen_and_counts.y);
    float3 error=p-s.p;
    if(dot(error,error)>tolerance*tolerance || abs(dot(error,s.n))>0.6*tolerance)return false;
    s.moving=movingReceiver(cam,s.p,px,gTextures[pc.motion].Load(int3(px,0)));
    light=screenDirect(s,px);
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
    if(screen)return true;
    SurfaceData surface;
    if(!hitSurface(cam,pc.bindings,hit,p,dir,0.07,surface))return false;
    s=(Surface)0;
    s.p=p;
    s.n=surface.n;
    s.ng=surface.ng;
    s.diffuse=diffuseResponse(surface);
    s.emission=surface.emission;
    s.revision=((GpuMaterial*)cam.cull_materials_bda)[surface.material].revision;
    RayBinding row=((RayBinding*)pc.bindings)[hit.instance+1];
    s.moving=(*(RayGeometry*)row.batch).dynamicNormals!=0;
    return true;
}
#endif

// Query visibility separately from lighting. A valid screen-space hit can
// avoid a TLAS traversal. An off-screen hit may avoid shading via a cache.
bool querySurface(GpuCamera cam,Surface from,float3 dir,float extent,
                  out Surface s,out bool screen,out float3 light) {
    float3 origin=offsetSurface(from.p,from.ng,dir);
    screen=screenRay(cam,origin,dir,extent,s,light);
    if(screen)return true;
#ifdef USE_RAY_QUERY
    RayHit hit;
    if(!closestSurface(cam,pc.bindings,pc.tlas,origin,dir,extent,hit))return false;
    return decodeHit(cam,hit,origin,dir,s,screen,light);
#else
    return false;
#endif
}
