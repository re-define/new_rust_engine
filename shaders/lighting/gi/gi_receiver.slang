struct Surface {
    float3 p, n, ng, diffuse, emission;
    uint material,revision;
    float diffuseScale,roughness,metal;
    float3 base;
    uint shading;
    bool moving;
    float speed;
};

bool loadSurface(GpuCamera cam, uint2 px, out Surface s) {
    s = (Surface)0;
    if (!reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,s.p)) return false;
    float rough, alpha, metal;
    bool foliage;
    if (!unpackGbufNormal(gTextures[pc.gbuf>>16].Load(int3(px,0)),s.n,rough,foliage,alpha)) return false;
    uint shading;
    float3 color;
    unpackGbufAlbedo(gTextures[pc.gbuf&65535u].Load(int3(px,0)),color,shading,metal);
    s.ng = s.n;
    s.base=color;
    s.shading=shading;
    s.metal=metal;
    s.roughness=rough;
    uint key=surfaceKey(cam,px);
    s.material=key&1023u;
    GpuMaterial m=surfaceMaterial(cam,s.material);
    s.revision=m.revision;
    if (shading != SHADING_EMITTER) {
        s.emission=coverageEmission(m,key);
        Lobes l=lobes(m,0);
        float ndv=max(dot(s.n,normalize(-s.p)),0.004);
        float3 f0=baseF0(l,color,metal);
        float oneMinusNdv=saturate(1.0-ndv);
        float f2=oneMinusNdv*oneMinusNdv;
        float f_dielectric=f0.r+(max(1.0-rough,f0.r)-f0.r)*(f2*f2*oneMinusNdv);
        s.diffuseScale=(1.0-f_dielectric)*(1.0-metal)*(1.0-l.transmission)*coatTransmission(l,ndv);
        s.diffuse=saturate(color)*s.diffuseScale;
    } else s.emission=color;
    return true;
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
