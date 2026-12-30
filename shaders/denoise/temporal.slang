// Histories are pre-exposure HDR. Every dispatch writes all pixels, including
// invalid or bypassed samples. A hole can never revive an old contribution.
import core.common;
#include "lighting/world_cache/world_lights.slang"
#include "sampling/validation.slang"

struct TemporalPush {
    uint64_t camera,vis,previous,current,source,oldPaths,paths;
    uint motion,normal,image,padding;
};
[[vk::push_constant]] ConstantBuffer<TemporalPush> pc;

struct Receiver {
    float3 p,n;
    float depth,roughness;
    float4 motion;
    uint lighting;
};
bool receiverShadow(uint2 px, float depth, out Receiver s) {
    s = (Receiver)0;
    float a;
    bool sggx;
    if (!unpackGbufNormal(gTextures[pc.normal].Load(int3(px, 0)), s.n, s.roughness, sggx, a)) return false;
    s.depth = depth;
    s.motion = gTextures[pc.motion].Load(int3(px, 0));
    return s.motion.w > 0;
}
bool receiver(GpuCamera cam, uint2 px, out Receiver s) {
    s = (Receiver)0;
    uint64_t v64 = ((uint64_t*)pc.vis)[px.y * cam.screen_and_counts.x + px.x];
    if (v64 == 0ull) return false;
    float a;
    bool sggx;
    if (!unpackGbufNormal(gTextures[pc.normal].Load(int3(px, 0)), s.n, s.roughness, sggx, a)) return false;
    float rev_z = asfloat(uint(v64 >> 32ull));
    s.depth = cam.cull_limits.w / max(rev_z, 1e-7);
    float2 uv = (float2(px) + 0.5) / float2(cam.screen_and_counts.xy);
    float2 ndc = uv * 2.0 - 1.0;
    float3 view_pos = float3((ndc + cam.jitter_and_flags.xy) * (s.depth / float2(cam.proj[0][0], cam.proj[1][1])), -s.depth);
    s.p = mul(transpose((float3x3)cam.view), view_pos);
    s.motion = gTextures[pc.motion].Load(int3(px, 0));
    return s.motion.w > 0;
}
uint2 guide(Receiver s,uint age) {
    return uint2(packGuide(s.depth,s.motion.w,age),historyNormal(s.n,s.lighting));
}
uint indexOf(GpuCamera cam,uint2 px) {
    return px.x+px.y*cam.screen_and_counts.x;
}
bool previousSample(GpuCamera cam,uint2 px,Receiver s,bool prevValid,out uint4 record) {
    record=0;
    if(s.motion.z<=0 || !prevValid) return false;
    HistoryPlane plane=previousPlane(cam,s.motion,float2(px),s.n,s.lighting);
    int2 tap=int2(round(plane.pixel));
    if(any(tap<0)||any(tap>=int2(cam.screen_and_counts.xy)))return false;
    record=((uint4*)pc.previous)[indexOf(cam,uint2(tap))];
    return compatible(plane,record.zw,tap)>0.6;
}
// 10x10 LDS tile of (viewDepth, shadowR) for `cs_shadow` 5-tap plus neighborhood (cuts vis64 + shadow loads 3.2x!).
groupshared float2 sShadowTile[100];

[shader("compute")]
[numthreads(8,8,1)]
void cs_shadow(uint3 id:SV_DispatchThreadID, uint3 gid:SV_GroupID, uint3 gtid:SV_GroupThreadID, uint lane:SV_GroupIndex){
    GpuCamera cam=*(GpuCamera*)pc.camera;
    int2 maxPx=int2(cam.screen_and_counts.xy)-1;
    int2 tileOrigin=int2(gid.xy*8u)-int2(1,1);
    uint64_t* vis64=(uint64_t*)pc.vis;
    for(uint k=lane;k<100u;k+=64u) {
        uint ly=k/10u;
        uint lx=k-ly*10u;
        int2 p=clamp(tileOrigin+int2(lx,ly),int2(0,0),maxPx);
        uint64_t vp=vis64[uint(p.y)*cam.screen_and_counts.x+uint(p.x)];
        if(vp==0ull) {
            sShadowTile[k]=float2(-1.0,1.0);
        } else {
            float d=cam.cull_limits.w/max(asfloat(uint(vp>>32ull)),1e-7);
            float sh=saturate(gTextures[pc.image].Load(int3(p,0)).r);
            sShadowTile[k]=float2(d,sh);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 px=id.xy;
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    if(i==0) stampPixels(cam,pc.current,1);
    Receiver s;
    uint4 outValue=uint4(asuint(1.0),0,0,0);
    uint cIdx=(gtid.y+1u)*10u+(gtid.x+1u);
    float2 centerTap=sShadowTile[cIdx];
    if(centerTap.x>0.0 && receiverShadow(px,centerTap.x,s)) {
        // Local emitters cannot invalidate primary shadow visibility.
        s.lighting=mixBits(cam.skyRevision^cam.surfaceEpoch)>>18;
        bool prevValid=validPixels(cam,pc.previous,1);
        float v=centerTap.y;
        float m2=v*v;
        uint age=1;
        uint4 old;
        if(previousSample(cam,px,s,prevValid,old)) {
            float lo=v,hi=v;
            float depthTol=max(0.08,0.06*s.depth);
            const int nbOff[4]={-1, 1, 10, -10};
            [unroll]for(int k=0;k<4;k++){
                float2 nb=sShadowTile[uint(int(cIdx)+nbOff[k])];
                if(nb.x<=0.0 || abs(nb.x-s.depth)>depthTol)continue;
                lo=min(lo,nb.y); hi=max(hi,nb.y);
            }
            float rawMean=asfloat(old.x);
            float variance=max(0.0,asfloat(old.y)-rawMean*rawMean);
            // Follow newly exposed umbrae immediately. Accumulate stochastic
            // visibility only within the current penumbra support.
            float radius=0.025+0.11*sqrt(variance);
            float mean=clamp(rawMean,lo-radius,hi+radius);
            float2 mvPx=s.motion.xy*float2(cam.screen_and_counts.xy);
            bool moving=dot(mvPx,mvPx)>4.0;
            bool clipped=abs(mean-rawMean)>0.05;
            age=min((old.z>>27)+1,(moving || clipped)?4u:10u);
            v=saturate(lerp(mean,v,1.0/age));
            // Resynchronize clamped second moment so lit->shadow transitions don't inflate variance 5x!
            float clampedM2=variance+mean*mean;
            m2=lerp(clampedM2,m2,1.0/age);
        }
        outValue=uint4(asuint(v),asuint(m2),guide(s,age));
    }
    ((uint4*)pc.current)[i]=outValue;
}

#include "effects/reflection_denoise.slang"
