// MegaLights reconstruction owns its history. Global, sky and emissive
// lighting are already in the target and never enter this filter.
import core.common;
#include "lighting/direct/mega_quality.slang"
#include "core/bsdf.slang"
#include "sampling/distribution.slang"
#include "sampling/metrics.slang"
#include "core/lighting_exposure.slang"
#include "lighting/world_cache/world_lights.slang"
#include "lighting/direct/direct_history.slang"

struct FilterPush {
    uint64_t camera,vis,previous,current,source,exitance,exposure;
    uint gbuf,io_slot,stride,brdf;
};
[[vk::push_constant]] ConstantBuffer<FilterPush> pc;

struct Receiver {
    float3 p,n;
    float rough,depth,noV;
};
bool receiver(GpuCamera cam,uint2 px,out Receiver s) {
    s=(Receiver)0;
    bool sggx;
    float a;
    if(!unpackGbufNormal(gTextures[pc.gbuf>>16].Load(int3(px,0)),s.n,s.rough,sggx,a) ||
        !reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,s.p))return false;
    s.depth=max(abs(mul(cam.view,float4(s.p,1)).z),1.e-4);
    s.noV=saturate(dot(s.n,normalize(-s.p)));
    return true;
}
uint indexOf(uint2 size,uint2 px) { return px.x+px.y*size.x; }

// Keep mean and RMS to preserve HDR highlights across a change in exposure.
float2 readMoments(uint packed) {
    float2 m=unpackPair(packed);
    return float2(m.x,m.y*m.y);
}
uint storeMoments(float2 m) {
    return packPair(min(65504,float2(m.x,sqrt(max(m.y,0)))));
}
float2 directMoments(float3 rgb) {
    float y=lightLuma(rgb);
    return float2(y,y*y);
}
struct DirectHistory {
    float3 diffuse,specular;
    float2 md,ms;
    float age;
};
static const uint CACHE_EDGE=12;
static const uint CACHE_TEXELS=CACHE_EDGE*CACHE_EDGE;

#include "lighting/direct/direct_denoise.slang"
#include "lighting/direct/direct_spatial.slang"
