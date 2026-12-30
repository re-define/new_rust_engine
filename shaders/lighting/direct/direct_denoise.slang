// Bilinear for the moments and age. For color, upgrade to a 12-tap
// Catmull-Rom only if all depth-tested taps exist. Dropping the corners
// matches the separable five-fetch texture approximation.
float4 cubicWeights(float x) {
    float x2=x*x,x3=x2*x;
    return float4(-0.5*x+x2-0.5*x3,1-2.5*x2+1.5*x3,
                  0.5*x+2*x2-1.5*x3,0.5*(x3-x2));
}
bool gatherDirect(GpuCamera cam,uint2 px,float4 motion,float noV,uint lights,float3 n,
                  out DirectHistory old,out bool cubic) {
    old=(DirectHistory)0;
    cubic=false;
    if(pc.previous==0 || motion.z<=0)return false;
    if(!validSignal(cam,directStamp(cam,pc.previous),pc.stride))return false;
    float2 previous=previousPixel(cam,float2(px),motion);
    uint2 size=cam.screen_and_counts.xy;
    if(any(previous<0) || any(previous>=size))return false;
    int2 base=int2(floor(previous));
    float2 f=frac(previous);
    float4 wx=cubicWeights(f.x),wy=cubicWeights(f.y);
    DirectRecord* history=(DirectRecord*)pc.previous;
    float3 cd=0,cs=0;
    float sum=0,csum=0;
    bool complete=all(base>=1) && all(base+2<int2(size));
    float depthTol=motion.z*(0.03/lerp(0.1,1.,saturate(noV)));
    [unroll]for(uint i=0;i<4;i++) {
        int2 d=int2(i&1u,i>>1);
        int2 q=base+d;
        if(any(q>=int2(size)))continue;
        DirectRecord r=history[indexOf(size,uint2(q))];
        if(!directTapTol(r.receiver,motion,depthTol,lights,n)) { complete=false;continue; }
        float2 b=1-abs(float2(d)-f);
        float w=b.x*b.y;
        float3 diffuse=unpackRadiance(r.color.x),specular=unpackRadiance(r.color.y);
        old.diffuse+=diffuse*w;
        old.specular+=specular*w;
        old.age+=unpackPair(r.support).x*w;
        old.md+=readMoments(r.moments.x)*w;
        old.ms+=readMoments(r.moments.y)*w;
        sum+=w;
        float t=wx[d.x+1]*wy[d.y+1];
        cd+=diffuse*t;
        cs+=specular*t;
        csum+=t;
    }
    if(sum<1.e-5)return false;
    if(complete) {
        [loop]for(uint k=0;k<8;k++) {
            int2 xy=int2(k&1u,(k&2u)!=0?2:-1);
            int2 d=k<4?xy:xy.yx;
            DirectRecord r=history[indexOf(size,uint2(base+d))];
            if(!directTapTol(r.receiver,motion,depthTol,lights,n)) { complete=false; break; }
            float w=wx[d.x+1]*wy[d.y+1];
            cd+=unpackRadiance(r.color.x)*w;
            cs+=unpackRadiance(r.color.y)*w;
            csum+=w;
        }
    }
    cubic=complete && csum>0.5;
    old.diffuse=cubic?max(0,cd/csum):old.diffuse/sum;
    old.specular=cubic?max(0,cs/csum):old.specular/sum;
    old.age/=sum;
    old.md/=sum;
    old.ms/=sum;
    return true;
}

struct Neighborhood {
    float3 d,s;
    float valid;
};
groupshared Neighborhood directTile[CACHE_TEXELS];

struct Bounds {
    float3 meanD,meanS,devD,devS;
};
Bounds directBounds(uint center,Neighborhood current) {
    Bounds b=(Bounds)0;
    float total=0;
    [unroll]for(int dy=-2;dy<=2;dy++) {
        [unroll]for(int dx=-2;dx<=2;dx++) {
            if(abs(dx)+abs(dy)==4)continue;
            Neighborhood a=directTile[center+dy*CACHE_EDGE+dx];
            float3 d=a.d-current.d,s=a.s-current.s;
            b.meanD+=d*a.valid;
            b.meanS+=s*a.valid;
            b.devD+=d*d*a.valid;
            b.devS+=s*s*a.valid;
            total+=a.valid;
        }
    }
    float inv=rcp(max(total,1.));
    b.meanD*=inv;
    b.meanS*=inv;
    b.devD=sqrt(max(0,b.devD*inv-b.meanD*b.meanD));
    b.devS=sqrt(max(0,b.devS*inv-b.meanS*b.meanS));
    b.meanD+=current.d;
    b.meanS+=current.s;
    return b;
}

// Use the same pre-exposed scale for the confidence floor, but keep the
// persistent signal in scene units. A change of EV never changes its energy.
float3 temporalLobe(float3 old,float3 current,float3 mean,float3 radius,
                    float floorWidth,float maxFrames,float oldAge,
                    inout float2 moments,out float confidence,out float age) {
    float3 prev=directChroma(old);
    float3 lo=min(current,mean-radius),hi=max(current,mean+radius);
    float3 clipped=clamp(prev,lo,hi);
    float3 displacement=(clipped-prev)/max(floorWidth,(hi-lo)*0.5);
    confidence=saturate(1-length(displacement));
    float3 history=directColor(lerp(clipped,prev,confidence));
    age=min(oldAge+1,min(lerp(4.,12.,confidence),maxFrames));
    float3 rgb=max(directColor(current),0);
    moments=lerp(moments,directMoments(rgb),1/age);
    return max(0,lerp(history,rgb,1/age));
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_direct(uint3 gid:SV_GroupID,uint3 tid:SV_GroupThreadID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    // Zero-local-light fast path: clear only the 16 B history stamp header so frame N+1 stays clean.
    if (pc.source == 0) {
        if (all(gid == 0) && lane == 0u) {
            uint* stamp = directStamp(cam, pc.current);
            stamp[0] = 0u; stamp[1] = 0u; stamp[2] = 0u; stamp[3] = 0u;
        }
        return;
    }
    uint2 px=gid.xy*8+tid.xy;
    uint2 size=cam.screen_and_counts.xy;
    DirectSignal* input=(DirectSignal*)pc.source;
    float exposure=lightingExposure(cam,pc.exposure,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    float specClamp=(16.0*sqrt(65504.0))/exposure;
    [loop]for(uint k=lane;k<CACHE_TEXELS;k+=64) {
        int2 q=int2(gid.xy*8+uint2(k%CACHE_EDGE,k/CACHE_EDGE))-2;
        Neighborhood a=(Neighborhood)0;
        if(all(q>=0) && all(q<int2(size))) {
            DirectSignal sRaw=input[indexOf(size,uint2(q))];
            if(supportedDirect(sRaw)) {
                a.d=directChroma(unpackRadiance(sRaw.diffuse));
                a.s=directChroma(unpackRadiance(sRaw.specular));
                a.s*=min(1.0,specClamp/max(a.s.x,1.e-6));
                a.valid=1.0;
            }
        }
        directTile[k]=a;
    }
    GroupMemoryBarrierWithGroupSync();
    if(any(px>=size))return;
    uint index=indexOf(size,px);
    if(index==0u)stampSignal(cam,directStamp(cam,pc.current),pc.stride);
    DirectRecord* output=(DirectRecord*)pc.current;
    DirectSignal raw=input[index];
    Receiver s;
    if(raw.quality==0u || !receiver(cam,px,s)) {
        output[index].receiver.x=0u;
        return;
    }
    float4 motion=gTextures[pc.io_slot].Load(int3(px,0));
    uint lights=directRevision(cam,s.p);
    float shading=directConfidence(raw);
    DirectHistory history;
    bool cubic;
    bool reuse=gatherDirect(cam,px,motion,s.noV,lights,s.n,history,cubic);
    bool fresh=supportedDirect(raw);
    uint64_t fb=viewFeedback(cam);
    accumulateCounter(fb,FB_DIRECT_VALID,uint(fresh));
    accumulateCounter(fb,FB_DIRECT_REUSE,uint(reuse));
    accumulateCounter(fb,FB_DIRECT_BICUBIC,uint(cubic));
    accumulateCounter(fb,FB_DIRECT_RECOVERED,uint(!fresh && reuse));
    if(!fresh && !reuse) {
        output[index].receiver.x=0u;
        return;
    }
    float2 trust=1;
    if(fresh) {
        uint center=tid.x+2+(tid.y+2)*CACHE_EDGE;
        Neighborhood current=directTile[center];
        if(reuse) {
            Bounds b=directBounds(center,current);
            float maxFrames=maxDirectFrames(shading);
            float scale=1+3*saturate((4-maxFrames)*0.5);
            float2 ages;
            history.diffuse=temporalLobe(history.diffuse,current.d,b.meanD,b.devD*scale,
                0.1/exposure,maxFrames,history.age,history.md,trust.x,ages.x);
            history.specular=temporalLobe(history.specular,current.s,b.meanS,b.devS*scale,
                0.1/exposure,maxFrames,history.age,history.ms,trust.y,ages.y);
            history.age=0.5*(ages.x+ages.y);
        } else {
            history.diffuse=max(0,directColor(current.d));
            history.specular=max(0,directColor(current.s));
            history.md=directMoments(history.diffuse);
            history.ms=directMoments(history.specular);
            history.age=1;
        }
    }
    DirectRecord r;
    // Stochastic rounding keeps sub-LSB changes alive over many updates.
    float rank=reuse?interleavedGradient(px,cam.screen_and_counts.w):0.5;
    r.color=uint2(packRadiance(history.diffuse,rank),packRadiance(history.specular,rank));
    r.moments=uint2(storeMoments(history.md),storeMoments(history.ms));
    r.receiver=uint2(packGuide(s.depth,motion.w,1),historyNormal(s.n,lights));
    r.confidence=packPair(trust);
    r.support=packPair(float2(round(history.age*8)/8,shading));
    output[index]=r;
}
