#include "effects/specular_path.slang"
uint specularMode() { return pc.paths==0?3u:4u; }
float hitRange(uint data){return float(data&8191u)/64.0;}
uint hitKind(uint data){return (data>>24)&3u;}
float hitRoughness(uint data){return float(data>>26)/63.0;}

// The 8x8 interior keeps each center in registers. The one-pixel border
// contributes neighbors only. Out-of-view and invisible taps stay misses;
// clamping to the edge would duplicate radiance at display boundaries.
groupshared uint2 sTrace[100];
groupshared float2 sDepthTag[100];
groupshared float3 sNormal[100];

bool stageReflectionTap(GpuCamera cam,uint2 px,uint k,out uint2 trace,out Receiver s) {
    trace=0;
    s=(Receiver)0;
    sTrace[k]=0;
    if(any(px>=cam.screen_and_counts.xy))return false;
    uint i=indexOf(cam,px);
    trace=((uint2*)pc.source)[i];
    if(trace.y==0)return false;
    uint64_t v64=((uint64_t*)pc.vis)[i];
    if(v64==0ull)return false;
    float4 normal=gTextures[pc.normal].Load(int3(px,0));
    s.motion=gTextures[pc.motion].Load(int3(px,0));
    s.depth=cam.cull_limits.w/max(asfloat(uint(v64>>32ull)),1e-7);
    // Only the center applies the invalid-normal sentinel. As in the original
    // gather, each neighbor is tested by depth, motion tag and oct normal.
    s.n=octDecode(normal.xy);
    sTrace[k]=trace;
    sDepthTag[k]=float2(s.depth,s.motion.w);
    sNormal[k]=s.n;
    return hasGbufNormal(normal) && s.motion.w>0;
}

float3 receiverPosition(GpuCamera cam, uint2 px, float depth) {
    float2 uv = (float2(px) + 0.5) / float2(cam.screen_and_counts.xy);
    float2 ndc = uv * 2.0 - 1.0;
    float3 view_pos = float3((ndc + cam.jitter_and_flags.xy) * (depth / float2(cam.proj[0][0], cam.proj[1][1])), -depth);
    return mul(transpose((float3x3)cam.view), view_pos);
}

struct ReconstructedReflection {
    float3 radiance,lo,hi;
};
ReconstructedReflection reconstructSpecular(GpuCamera cam,Receiver s,uint centerIdx,uint2 trace) {
    float3 center=unpackRadiance(trace.x);
    ReconstructedReflection result={center,center,center};
    float rough=hitRoughness(trace.y);
    float t=hitRange(trace.y);
    // The projected lobe, clipped to the local sampling footprint.
    float alpha=rough*rough;
    float radius=alpha*t*abs(cam.proj[1][1])*cam.screen_and_counts.y/max(0.1,s.depth+t);
    float spatial=smoothstep(0.6,3.0,radius)*smoothstep(0.085,0.19,rough);
    float invRangeTol=rcp(0.06+0.15*t);
    float depthTol=max(0.04,0.035*s.depth);
    float invAngDenom=rcp(max(0.0004,2.0*alpha*alpha));
    float wsum=1;
    [loop]for(int k=0;k<9;k++){
        if(k==4)continue;
        int2 offset=int2(k%3-1,k/3-1);
        uint tap=uint(int(centerIdx)+offset.y*10+offset.x);
        uint2 other=sTrace[tap];
        if(hitKind(other.y)==0 || abs(hitRoughness(other.y)-rough)>0.05)continue;
        float agreement=abs(hitRange(other.y)-t)*invRangeTol;
        if(spatial<=0.0 && agreement>=1.0)continue;
        float2 depthTag=sDepthTag[tap];
        if(abs(depthTag.x-s.depth)>depthTol || depthTag.y!=s.motion.w)continue;
        float3 n=sNormal[tap];
        float angle2=dot(n-s.n,n-s.n);
        float angular=saturate(1.0-angle2*invAngDenom);
        if(angular<=0.0)continue;
        float3 sample=unpackRadiance(other.x);
        if(agreement<1.0) {
            result.lo=min(result.lo,sample);
            result.hi=max(result.hi,sample);
        }
        if(spatial>0.0) {
            float off2=float(offset.x*offset.x+offset.y*offset.y);
            float w=exp2(-off2-0.5*agreement*agreement)*angular*spatial;
            result.radiance+=sample*w;
            wsum+=w;
        }
    }
    if(wsum>1.0) result.radiance/=wsum;
    return result;
}

struct MirrorSample {
    float3 radiance;
    float moment;
    uint age;
};
bool mirrorHistory(GpuCamera cam,uint2 px,Receiver s,uint data,bool prevValid,out MirrorSample old,out float trust) {
    old=(MirrorSample)0;trust=0;
    if(s.motion.z<=0 || !prevValid)return false;
    float rough=hitRoughness(data);
    float t=hitRange(data);
    float3 v=normalize(s.p);
    float3 ray=measuredDirection(pc.paths,indexOf(cam,px),cam.screen_and_counts.w,reflect(v,s.n));
    float3 hit=s.p+ray*t;
    float3 oldHit=hit;
    float2 size=float2(cam.screen_and_counts.xy);
    if(hitKind(data)!=3) {
        // When reflected geometry is in the primary view, follow its own
        // motion, even if the reflecting floor never moved.
        float4 projected=mul(cam.view_proj,float4(hit,1));
        if(projected.w<=0)return false;
        float2 hitUV=0.5*(projected.xy/projected.w+1);
        if(any(hitUV<0)||any(hitUV>=1))return false;
        uint2 q=min(uint2(hitUV*size),cam.screen_and_counts.xy-1);
        float3 visible;
        if(!reconstructWorldPosFromVis64(cam,pc.vis,q,cam.screen_and_counts.xy,visible) ||
           length(visible-hit)>max(0.12,length(hit)*4.0/size.y))return false;
        float4 m=gTextures[pc.motion].Load(int3(q,0));
        if(m.z<=0)return false;
        oldHit=previousPosition(cam,previousPixel(cam,float2(q),m),m.z);
    }
    HistoryPlane plane=previousPlane(cam,s.motion,float2(px),s.n,s.lighting);
    float3 previousReceiver=previousPosition(cam,plane.pixel,s.motion.z);
    // Reproject the virtual image behind the receiver plane. Stable rough
    // surfaces increasingly favor receiver motion over a perfect mirror.
    float3 virtualPoint=oldHit-2*s.n*dot(oldHit-previousReceiver,s.n);
    float4 h=mul(cam.prev_view_proj,float4(virtualPoint,1));
    if(h.w<0.05)return false;
    float2 mirrorUV=0.5*(1+h.xy/h.w-cam.previousJitter);
    float2 reflectedPixel=mirrorUV*size-0.5;
    float blend=smoothstep(0.20,0.46,rough);
    float2 tapF=lerp(reflectedPixel,plane.pixel,blend);
    float limit=0.06+t*(0.018+0.26*rough*rough)+2.5*length(s.p)/size.y;
    float3 radiance=0;
    float moment=0,age=0;
    float total=0;
    [unroll]for(uint k=0;k<4;k++) {
        int2 tap=int2(floor(tapF))+int2(k&1,k>>1);
        if(any(tap<0)||any(tap>=int2(size)))continue;
        float2 tent=1-abs(float2(tap)-tapF);
        float tentW=tent.x*tent.y;
        if(tentW<1e-4)continue;
        uint4 a=((uint4*)pc.previous)[indexOf(cam,uint2(tap))];
        // Screen tracing and an on-screen ray query are alternative
        // measurements of the same surface. Validate the actual endpoint.
        float support=compatible(plane,a.zw,tap);
        if(support<0.83 || hitKind(a.y)==0 || abs(hitRoughness(a.y)-rough)>0.045)continue;
        float3 oldP=previousPosition(cam,float2(tap),unpackPair(a.z).x);
        float3 oldR=reflect(normalize(oldP-cam.previousEye.xyz),previousNormal(a.w));
        oldR=measuredDirection(pc.oldPaths,indexOf(cam,uint2(tap)),cam.screen_and_counts.w-1,oldR);
        float3 priorHit=oldP+oldR*hitRange(a.y);
        float w=tentW*support*(1-smoothstep(limit*0.35,limit,length(priorHit-oldHit)));
        total+=w;
        radiance+=unpackRadiance(a.x)*w;
        moment+=float((a.y>>13)&7u)*w;
        age+=float(a.z>>27)*w;
    }
    trust=saturate(2*total)*float((data>>16)&255u)/255;
    if(hitKind(data)==3u) trust*=0.80;
    if(trust<=0.08)return false;
    old.radiance=radiance/total;
    old.moment=moment/(total*7);
    old.age=uint(round(age/total));
    return true;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_specular(uint3 id:SV_DispatchThreadID,uint3 local:SV_GroupThreadID,uint lane:SV_GroupIndex){
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=id.xy;
    uint centerIdx=(local.y+1u)*10u+local.x+1u;
    uint2 trace;
    Receiver s;
    bool valid=stageReflectionTap(cam,px,centerIdx,trace,s);
    if(lane<36u) {
        // Top and bottom rows, then both sides of the eight interior rows.
        uint k=lane<20u ? (lane<10u ? lane : lane+80u)
                         : (lane-20u)/2u*10u+10u+(lane&1u)*9u;
        int2 q=int2(px-local.xy)+int2(k%10u,k/10u)-1;
        uint2 unused;
        Receiver border;
        stageReflectionTap(cam,uint2(q),k,unused,border);
    }
    GroupMemoryBarrierWithGroupSync();
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    if(i==0)stampPixels(cam,pc.current,specularMode());
    bool prevValid=validPixels(cam,pc.previous,specularMode());
    if(trace.y==0) {
        // A reflected sign can leave a stationary floor in one frame.
        // Preserve a one-frame reactive bit, never the old reflected color.
        uint disappeared=0;
        if(prevValid) {
            float4 motion=gTextures[pc.motion].Load(int3(px,0));
            if(motion.z>0) {
                int2 tap=int2(round(previousPixel(cam,float2(px),motion)));
                if(all(tap>=0) && all(tap<int2(cam.screen_and_counts.xy))) {
                    uint prior=((uint4*)pc.previous)[indexOf(cam,uint2(tap))].y;
                    if(hitKind(prior)!=0)disappeared=7u<<13;
                }
            }
        }
        ((uint4*)pc.current)[i]=uint4(0,disappeared,0,0);
        return;
    }
    if(!valid){
        ((uint4*)pc.current)[i]=0;
        return;
    }
    s.p=receiverPosition(cam,px,s.depth);
    s.lighting=historyLighting(cam,s.p);
    ReconstructedReflection neighbors=reconstructSpecular(cam,s,centerIdx,trace);
    float3 value=neighbors.radiance;
    uint age=1;
    MirrorSample old;
    float trust;
    float moment=0;
    if(mirrorHistory(cam,px,s,trace.y,prevValid,old,trust)){
        float3 lo=neighbors.lo,hi=neighbors.hi;
        float rough=hitRoughness(trace.y);
        float3 prior=old.radiance;
        float difference=lightLuma(abs(prior-value))/(0.025+lightLuma(value)+lightLuma(prior));
        moment=lerp(old.moment,difference*difference,0.35);
        float3 radius=0.004+(0.1+0.45*rough)*(hi-lo)+0.08*sqrt(moment)*value;
        prior=clamp(prior,max(0.0,lo-radius),hi+radius);
        float reactive=1.0-smoothstep(0.15,0.70,difference);
        uint limit=1+uint((5.0+12.0*rough)*trust*reactive);
        age=min(old.age+1,limit);
        value=lerp(prior,value,1.0/age);
    }else if(s.motion.z>0 && prevValid) {
        int2 tap=int2(round(previousPixel(cam,float2(px),s.motion)));
        if(all(tap>=0) && all(tap<int2(cam.screen_and_counts.xy))) {
            uint2 prev=((uint4*)pc.previous)[indexOf(cam,uint2(tap))].xy;
            float3 prior=unpackRadiance(prev.x);
            moment=smoothstep(0.25,0.85,lightLuma(abs(value-prior))/(0.05+lightLuma(value+prior)));
        }
    } else if(s.motion.z<=0) {
        moment=1.0;
    }
    uint metadata=trace.y|(uint(round(saturate(moment)*7))<<13);
    ((uint4*)pc.current)[i]=uint4(packRadiance(value),metadata,guide(s,age));
}
