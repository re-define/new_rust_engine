// Histories are pre-exposure HDR. Every dispatch writes all pixels, including
// invalid or bypassed samples. A hole can never revive an old contribution.
import common;
#include "light_sampling.slang"
#include "world_lights.slang"
#include "history.slang"
#include "light_reservoir.slang"

struct TemporalPush {
    uint64_t camera,vis,previous,current,source,oldTiles,tiles;
    uint motion,normal,image,padding;
};
[[vk::push_constant]] ConstantBuffer<TemporalPush> pc;

struct Receiver {
    float3 p,n;
    float depth,roughness;
    float4 motion;
    uint lighting;
};
bool receiver(GpuCamera cam,uint2 px,out Receiver s) {
    s=(Receiver)0;
    float a;
    bool sggx;
    if(!unpackGbufNormal(gTextures[pc.normal].Load(int3(px,0)),s.n,s.roughness,sggx,a) ||
       !reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,s.p)) return false;
    s.depth=abs(mul(cam.view,float4(s.p,1)).z);
    s.motion=gTextures[pc.motion].Load(int3(px,0));
    return s.motion.w>0;
}
uint2 guide(Receiver s,uint age) {
    return uint2(packGuide(s.depth,s.motion.w,age),historyNormal(s.n,s.lighting));
}
uint indexOf(GpuCamera cam,uint2 px) {
    return px.x+px.y*cam.screen_and_counts.x;
}
uint neighbor(GpuCamera cam,uint2 px,int2 d) {
    return indexOf(cam,uint2(clamp(int2(px)+d,0,int2(cam.screen_and_counts.xy)-1)));
}
float luma(float3 c) {return dot(c,float3(0.2126,0.7152,0.0722));}

bool previousSample(GpuCamera cam,uint2 px,Receiver s,uint signal,out uint4 record) {
    record=0;
    if(s.motion.z<=0 || !validPixels(cam,pc.previous,signal)) return false;
    HistoryPlane plane=previousPlane(cam,s.motion,float2(px),s.n,s.lighting);
    int2 tap=int2(round(plane.pixel));
    if(any(tap<0)||any(tap>=int2(cam.screen_and_counts.xy)))return false;
    record=((uint4*)pc.previous)[indexOf(cam,uint2(tap))];
    return compatible(plane,record.zw,tap)>0.6;
}
static const int2 plusKernel[4]={int2(-1,0),int2(1,0),int2(0,1),int2(0,-1)};

[shader("compute")]
[numthreads(8,8,1)]
void cs_shadow(uint3 id:SV_DispatchThreadID){
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=id.xy;
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    if(i==0) stampPixels(cam,pc.current,1);
    Receiver s;
    uint4 outValue=uint4(asuint(1.0),0,0,0);
    if(receiver(cam,px,s)) {
        // Local emitters cannot invalidate primary shadow visibility.
        s.lighting=mixBits(cam.skyRevision^cam.surfaceEpoch)>>18;
        float v=saturate(gTextures[pc.image].Load(int3(px,0)).r);
        float m2=v*v;
        uint age=1;
        uint4 old;
        if(previousSample(cam,px,s,1,old)) {
            float lo=v,hi=v;
            [unroll]for(int k=0;k<4;k++){
                int2 p=clamp(int2(px)+plusKernel[k],0,int2(cam.screen_and_counts.xy)-1);
                float w=gTextures[pc.image].Load(int3(p,0)).r;
                lo=min(lo,w); hi=max(hi,w);
            }
            float mean=asfloat(old.x);
            float variance=max(0.0,asfloat(old.y)-mean*mean);
            // Follow newly exposed umbrae immediately. Accumulate stochastic
            // visibility only within the current penumbra support.
            float radius=0.025+0.11*sqrt(variance);
            mean=clamp(mean,lo-radius,hi+radius);
            bool moving=length(s.motion.xy*cam.screen_and_counts.xy)>2.0;
            age=min((old.z>>27)+1,moving?4u:10u);
            v=saturate(lerp(mean,v,1.0/age));
            m2=lerp(asfloat(old.y),m2,1.0/age);
        }
        outValue=uint4(asuint(v),asuint(m2),guide(s,age));
    }
    ((uint4*)pc.current)[i]=outValue;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_direct(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=id.xy;
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    if(i==0) stampPixels(cam,pc.current,2);
    uint* signal=(uint*)pc.source;
    uint raw=signal[i];
    Receiver s;
    if(raw==0 || !receiver(cam,px,s)) {
        ((uint4*)pc.current)[i]=0;
        return;
    }
    // Only the sampled local contribution enters this history.
    s.lighting=mixBits(localRevision(cam,s.p)^cam.surfaceEpoch)>>18;
    float3 value=unpackRadiance(raw-1u);
    float3 filtered=value;
    float y=luma(value);
    float2 moments=float2(y,min(y*y,65000.0));
    uint age=1;
    uint4 old;
    bool valid=previousSample(cam,px,s,2,old);
    // A reset has no temporal support. Use only current samples from the
    // same receiver and avoid widening a narrow highlight across a crease.
    float3 sum=value,sum2=value*value;
    float count=1;
    [unroll]for(int k=0;k<4;k++) {
        int2 tap=int2(px)+plusKernel[k];
        if(any(tap<0) || any(tap>=int2(cam.screen_and_counts.xy)))continue;
        uint v=signal[indexOf(cam,uint2(tap))];
        if(v==0)continue;
        float4 m=gTextures[pc.motion].Load(int3(tap,0));
        if(m.w!=s.motion.w || abs(m.z-s.motion.z)>max(0.05,0.04*s.motion.z))continue;
        float3 n;
        float roughness,a;
        bool sggx;
        if(!unpackGbufNormal(gTextures[pc.normal].Load(int3(tap,0)),n,roughness,sggx,a)
          || dot(n,s.n)<0.94 || abs(s.roughness-roughness)>0.12)continue;
        float3 c=unpackRadiance(v-1u);
        sum+=c;sum2+=c*c;count++;
    }
    float3 avg=sum/count;
    // A moving blocker can expose a whole bank of lamps without
    // changing the receiver, material or lamp revisions.
    bool changed = !valid;
    if (valid && pc.oldTiles != 0) {
        uint2 grid = (cam.screen_and_counts.xy + 7) / 8;
        uint tile = (px.y/8) * grid.x + px.x/8;
        float2 uv = (float2(px)+0.5)/cam.screen_and_counts.xy;
        VisibilityGuide now = ((VisibilityGuide*)(pc.tiles+16))[tile];
        VisibilityGuide last = readGuide(cam,pc.oldTiles,uv,s.motion);
        changed = visibilityChanged(now,last);
    }
    if (changed) {
        // Cold starts and disocclusions use only current illumination.
        filtered=avg;
        float mean=luma(avg);
        moments=float2(mean,min(mean*mean,65000.0));
    } else {
        float3 sigma=sqrt(max(0,sum2/count-avg*avg));
        float2 previous=unpackPair(old.y);
        float noise=sqrt(max(0.0,previous.y-previous.x*previous.x));
        float3 radius=0.01+1.6*sigma+min(0.12*noise,0.25*avg);
        float3 prior=unpackRadiance(old.x);
        float3 clipped=clamp(prior,max(0.0,min(value,avg-radius)),max(value,avg+radius));
        float rejected=luma(abs(prior-clipped))/(0.01+luma(prior));
        float speed=length(s.motion.xy*cam.screen_and_counts.xy);
        uint limit=uint(lerp(14.0,3.0,saturate(speed/10.0+rejected)));
        age=min((old.z>>27)+1,limit);
        filtered=lerp(clipped,value,1.0/age);
        moments=lerp(previous,moments,1.0/age);
    }
    // Add the correction to the original FP16 lighting, keeping the
    // deterministic part intact, including during history resets.
    float4 original=gStorageImages[pc.image][px];
    original.rgb=max(0.0,original.rgb+filtered-value);
    gStorageImages[pc.image][px]=original;
    ((uint4*)pc.current)[i]=uint4(packRadiance(filtered),packPair(moments),guide(s,age));
}

float hitRange(uint data){return float(data&8191u)/64.0;}
uint hitKind(uint data){return (data>>24)&3u;}
float hitRoughness(uint data){return float(data>>26)/63.0;}

bool mirrorHistory(GpuCamera cam,uint2 px,Receiver s,uint data,out uint4 old,out float trust) {
    old=0;trust=0;
    if(s.motion.z<=0 || !validPixels(cam,pc.previous,3))return false;
    float rough=hitRoughness(data);
    float t=hitRange(data);
    float3 v=normalize(s.p);
    float3 hit=s.p+reflect(v,s.n)*t;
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
    float2 tapF=lerp(mirrorUV*size-0.5,plane.pixel,smoothstep(0.20,0.46,rough));
    int2 tap=int2(round(tapF));
    if(any(tap<0)||any(tap>=int2(size)))return false;
    old=((uint4*)pc.previous)[indexOf(cam,uint2(tap))];
    if(compatible(plane,old.zw,tap)<0.83 || hitKind(old.y)!=hitKind(data) ||
       abs(hitRoughness(old.y)-rough)>0.045) return false;
    float3 oldP=previousPosition(cam,float2(tap),unpackPair(old.z).x);
    float3 oldR=reflect(normalize(oldP-cam.previousEye.xyz),previousNormal(old.w));
    float3 priorHit=oldP+oldR*hitRange(old.y);
    float limit=0.06+t*(0.018+0.26*rough*rough)+2.5*length(s.p)/size.y;
    float confidence=float((data>>16)&255u)/255.0;
    trust=confidence*(1.0-smoothstep(limit*0.35,limit,length(priorHit-oldHit)));
    if(hitKind(data)==3u) trust*=0.80;
    return trust>0.08;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_specular(uint3 id:SV_DispatchThreadID){
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=id.xy;
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    if(i==0)stampPixels(cam,pc.current,3);
    uint2* source=(uint2*)pc.source;
    uint2 trace=source[i];
    Receiver s;
    if(trace.y==0) {
        // A reflected sign can leave a stationary floor in one frame.
        // Preserve a one-frame reactive bit, never the old reflected color.
        uint disappeared=0;
        if(validPixels(cam,pc.previous,3)) {
            float4 motion=gTextures[pc.motion].Load(int3(px,0));
            int2 tap=int2(round(previousPixel(cam,float2(px),motion)));
            if(motion.z>0 && all(tap>=0) && all(tap<int2(cam.screen_and_counts.xy))) {
                uint prior=((uint4*)pc.previous)[indexOf(cam,uint2(tap))].y;
                if(hitKind(prior)!=0)disappeared=7u<<13;
            }
        }
        ((uint4*)pc.current)[i]=uint4(0,disappeared,0,0);
        return;
    }
    if(!receiver(cam,px,s)){
        ((uint4*)pc.current)[i]=0;
        return;
    }
    s.lighting=historyLighting(cam,s.p);
    float3 value=unpackRadiance(trace.x);
    uint age=1;
    uint4 old;
    float trust;
    float moment=0;
    if(mirrorHistory(cam,px,s,trace.y,old,trust)){
        float3 lo=value,hi=value;
        float rough=hitRoughness(trace.y);
        [unroll]for(int k=0;k<4;k++){
            uint2 q=source[neighbor(cam,px,plusKernel[k])];
            if(hitKind(q.y)!=hitKind(trace.y) || abs(hitRange(q.y)-hitRange(trace.y))>0.15+0.1*hitRange(trace.y))continue;
            float3 c=unpackRadiance(q.x);
            lo=min(lo,c);hi=max(hi,c);
        }
        float3 prior=unpackRadiance(old.x);
        float difference=luma(abs(prior-value))/(0.025+luma(value)+luma(prior));
        float previousMoment=float((old.y>>13)&7u)/7.0;
        moment=lerp(previousMoment,difference*difference,0.35);
        float3 radius=0.004+(0.1+0.45*rough)*(hi-lo)+0.08*sqrt(moment)*value;
        prior=clamp(prior,max(0.0,lo-radius),hi+radius);
        float reactive=1.0-smoothstep(0.15,0.70,difference);
        uint limit=1+uint((5.0+12.0*rough)*trust*reactive);
        age=min((old.z>>27)+1,limit);
        value=lerp(prior,value,1.0/age);
    }else if(validPixels(cam,pc.previous,3)) {
        int2 tap=int2(round(previousPixel(cam,float2(px),s.motion)));
        if(all(tap>=0) && all(tap<int2(cam.screen_and_counts.xy))) {
            uint2 prev=((uint4*)pc.previous)[indexOf(cam,uint2(tap))].xy;
            float3 prior=unpackRadiance(prev.x);
            moment=smoothstep(0.25,0.85,luma(abs(value-prior))/(0.05+luma(value+prior)));
        }
    }
    uint metadata=trace.y|(uint(round(saturate(moment)*7))<<13);
    ((uint4*)pc.current)[i]=uint4(packRadiance(value),metadata,guide(s,age));
}
