#include "lighting/direct/direct_brdf.slang"

struct DirectReceiver {
    float3 p,n,v,reflection,albedo,emission;
    float metal,rough,alpha;
    uint shading,offset;
    Lobes layers;
};
bool loadReceiver(GpuCamera cam,uint64_t vis,uint2 px,out DirectReceiver s) {
    s=(DirectReceiver)0;
    float4 n=gTextures[pc.gbuf>>16].Load(int3(px,0));
    bool sggx;
    if(!unpackGbufNormal(n,s.n,s.rough,sggx,s.alpha) ||
        !reconstructWorldPosFromVis64(cam,vis,px,cam.screen_and_counts.xy,s.p))return false;
    unpackGbufAlbedo(gTextures[pc.gbuf&65535].Load(int3(px,0)),s.albedo,s.shading,s.metal);
    if(s.shading==SHADING_EMITTER)return true;
    if(s.shading!=SHADING_FOLIAGE || !sggx)s.alpha=0;
    s.v=normalize(-s.p);
    s.reflection=reflect(-s.v,s.n);
    s.layers=pixelLobes(cam,px,s.emission);
    float2 uv=(float2(px)+0.5)/cam.screen_and_counts.xy;
    s.offset=lightGridOffset(uv,max(-mul(cam.view,float4(s.p,1)).z,LG_Z_NEAR));
    return true;
}
LightResponse localResponse(GpuLight l,DirectReceiver s) {
    return evalLocalLight(l,s.p,s.n,s.v,s.reflection,s.albedo,s.metal,s.rough,s.shading,s.alpha,s.layers);
}
