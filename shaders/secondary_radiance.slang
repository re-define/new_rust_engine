// Evaluate one surface along a glossy or transmitted ray. The caller can
// replace a projection only if it refers to the same side of the same surface.
bool visibleRadiance(GpuCamera cam,uint64_t vis,uint source,uint normal,float3 p,float3 dir,
                     out float3 light) {
    light=0;
    uint2 px;
    float3 q;
    if(!projectPixel(cam,p,px) ||
       !reconstructWorldPosFromVis64(cam,vis,px,cam.screen_and_counts.xy,q)) return false;
    if(distance(p,q)>max(0.035,1.8*length(p)/cam.screen_and_counts.y)) return false;
    float3 n;
    float rough,alpha;
    bool sggx;
    if(!unpackGbufNormal(gTextures[normal].Load(int3(px,0)),n,rough,sggx,alpha) ||
       dot(dir,n)>-0.025) return false;
    light=gTextures[source].Load(int3(px,0)).rgb;
    return true;
}
#ifdef USE_RAY_QUERY
float3 outgoingRadiance(GpuCamera cam,uint64_t lights,uint64_t tlas,uint64_t table,
                       uint64_t skySh,SurfaceData s) {
    float3 direct=secondaryLight(cam,lights,tlas,table,s);
    return direct+diffuseResponse(s)*evalSkyLightSH(skySh,s.n)*skyScale(cam);
}
#endif
