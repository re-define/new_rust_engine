import core.common;
#include "core/bsdf.slang"

struct GuidePush {
    uint64_t camera,visibility,reflections,indirect;
    uint motion,albedo,normal,brdf;
    uint depthOut,motionOut,diffuseOut,specularOut,normalOut,distanceOut,diffuseDistanceOut,changeOut;
};
[[vk::push_constant]] ConstantBuffer<GuidePush> pc;

#include "post/reconstruction_guides.slang"

[shader("compute")]
[numthreads(8,8,1)]
void cs_main(uint3 tid:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=tid.xy;
    uint2 size=cam.screen_and_counts.xy;
    if(any(px>=size))return;
    uint index=px.y*size.x+px.x;
    uint64_t hit=((uint64_t*)pc.visibility)[index];
    float depth=asfloat(uint(hit>>32ull));
    bool valid=hit!=0 && isfinite(depth) && depth>0;
    depth=valid?saturate(depth):0;
    float2 ndc=(float2(px)+0.5)/float2(size)*2.0-1.0;
    float4 world=mul(cam.inv_view_proj,float4(ndc,depth,1.0));
    if(!valid)world.w=0;
    float4 motion=valid?gTextures[pc.motion].Load(int3(px,0)):float4(0);
    float2 delta=previousOffset(cam,ndc,world,motion)*float2(size);
    gStorageImages[pc.depthOut][px]=float4(depth,0,0,0);
    gStorageImages[pc.motionOut][px]=float4(clamp(delta,-65504.0,65504.0),0,0);
    if(pc.diffuseOut==0xffffffffu)return;

    float3 diffuse=0,specular=0,n;
    float4 normalRough=0;
    float rough,alpha;
    bool sggx;
    uint metadata=0;
    if(valid && unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),n,rough,sggx,alpha)){
        float3 base;
        float metal;
        uint shading;
        unpackGbufAlbedo(gTextures[pc.albedo].Load(int3(px,0)),base,shading,metal);
        float nv=saturate(dot(n,normalize(-world.xyz)));
        float eff_rough = sggx ? sqrt(saturate(rough * rough + alpha * 0.35)) : rough;
        normalRough=float4(n,saturate(eff_rough));
        if(shading!=SHADING_EMITTER){
            Lobes l=pixelLobes(cam,px);
            float f=coatTransmission(l,nv);
            float coat=l.coat*schlick(nv,0.04);
            diffuse=saturate(base*(1.0-metal)*(1.0-l.transmission)*f);
            specular=saturate(layerSpecular(l,base,metal,nv,eff_rough,pc.brdf)*f*f+coat);
        }
        if(pc.reflections!=0)metadata=((uint2*)pc.reflections)[index].y;
    }
    gStorageImages[pc.diffuseOut][px]=float4(diffuse,1);
    gStorageImages[pc.specularOut][px]=float4(specular,1);
    gStorageImages[pc.normalOut][px]=normalRough;
    float2 indirect=float2(65504,0);
    if(valid && pc.indirect!=0) {
        uint word=((uint*)pc.indirect)[index];
        indirect=unpackHalf2(word);
    }
    float biasCurrent = (valid && motion.z <= 0.0 && motion.w > 0.0) ? 1.0 : saturate(indirect.y);
    gStorageImages[pc.diffuseDistanceOut][px]=float4(indirect.x,0,0,0);
    gStorageImages[pc.changeOut][px]=float4(biasCurrent,0,0,0);
    gStorageImages[pc.distanceOut][px]=float4(reflectedDistance(metadata),0,0,0);
}
