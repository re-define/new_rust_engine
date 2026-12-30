// Evaluate one surface along a glossy or transmitted ray. The caller can
// replace a projection only if it refers to the same side of the same surface.
bool visibleProjection(GpuCamera cam,uint64_t vis,uint normal,float3 p,float3 dir,
                       out uint2 px,out float2 uv) {
    float3 q;
    if(!projectUV(cam,p,px,uv) ||
       !reconstructWorldPosFromVis64(cam,vis,px,cam.screen_and_counts.xy,q)) return false;
    if(distance(p,q)>max(0.035,1.8*length(p)/cam.screen_and_counts.y)) return false;
    float3 n;
    float rough,alpha;
    bool sggx;
    if(!unpackGbufNormal(gTextures[normal].Load(int3(px,0)),n,rough,sggx,alpha) ||
       dot(dir,n)>-0.025) return false;
    return true;
}
#if defined(USE_RAY_QUERY) && !defined(RAY_TRACE_ONLY)
float3 outgoingRadiance(GpuCamera cam, uint64_t tlas, uint64_t skySh, uint skySlot,
                        float3 rayDir, SurfaceData s, uint path = 0u) {
    float3 diffuse = diffuseResponse(s);
    float3 direct = diffuseHitLighting(cam, tlas, s.p, s.ng, s.n, diffuse, s.emission, path);
    float3 env = any(diffuse > 0.0) ? diffuse * evalSkyLightSH(skySh, s.n) : float3(0.0);
    // Give off-screen reflected/transmitted metals single-bounce sky IBL instead of pitch black.
    if (s.metal > 0.01) {
        env += s.base * s.metal * sampleSkyPrefilter(skySlot, reflect(rayDir, s.n), s.rough);
    }
    return direct + env;
}
#endif
