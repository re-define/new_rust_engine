#include "direct_signal.slang"
#include "sampling/sequence.slang"

// HDR history is captured before the spatial pass. Store RMS rather
// than Y^2 in the second half to avoid a 256-unit highlight ceiling.
struct DirectRecord {
    uint2 color, moments;
    uint2 receiver;
    uint ages, support;
};
uint* directStamp(GpuCamera cam,uint64_t base) {
    return (uint*)((DirectRecord*)base+cam.screen_and_counts.x*cam.screen_and_counts.y);
}
float2 readMoments(uint v) {
    float2 m=unpackPair(v);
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
    float3 d,s;
    float2 ages,md,ms;
};

bool changedVisibility(GpuCamera cam,uint2 px,float4 motion) {
    if(pc.oldTiles==0)return false;
    uint2 size=cam.screen_and_counts.xy;
    uint tile=px.x/8+px.y/8*((size.x+7)/8);
    VisibilityGuide now=((VisibilityTile*)(pc.tiles+16))[tile].votes;
    VisibilityGuide old=readGuide(cam,pc.oldTiles,(float2(px)+0.5)/size,motion);
    return visibilityChanged(now,old);
}

// Reject taps separately before normalizing the bilinear footprint. At
// boundaries a valid minority may be all that survives reprojection.
bool gatherDirect(GpuCamera cam,uint2 px,Receiver s,out DirectHistory old) {
    old=(DirectHistory)0;
    if(pc.previous==0 || s.motion.z<=0)return false;
    if(!validSignal(cam,directStamp(cam,pc.previous),pc.sampleStride) || changedVisibility(cam,px,s.motion))return false;
    HistoryPlane plane=previousPlane(cam,s.motion,float2(px),s.n,s.lighting);
    float sum=0;
    [unroll]for(uint k=0;k<4;k++) {
        int2 tap=int2(floor(plane.pixel))+int2(k&1u,k>>1u);
        if(any(tap<0)||any(tap>=int2(cam.screen_and_counts.xy)))continue;
        float2 b=1-abs(float2(tap)-plane.pixel);
        float w=b.x*b.y;
        if(w<1e-5)continue;
        DirectRecord a=((DirectRecord*)pc.previous)[indexOf(cam,uint2(tap))];
        float roughness=float(a.support>>24u)/255;
        float match=compatible(plane,a.receiver,tap);
        if(match<0.6 || abs(s.roughness-roughness)>0.08)continue;
        w*=match;
        sum+=w;
        old.d+=w*unpackRadiance(a.color.x);
        old.s+=w*unpackRadiance(a.color.y);
        old.md+=w*readMoments(a.moments.x);
        old.ms+=w*readMoments(a.moments.y);
        old.ages+=w*unpackPair(a.ages);
    }
    if(sum<0.01)return false;
    old.d/=sum; old.s/=sum;
    old.md/=sum; old.ms/=sum;
    old.ages/=sum;
    return true;
}

struct Neighborhood {
    float3 sum,squares;
    float count;
};
void includeLobe(inout Neighborhood b,float3 v) {
    float3 ycc=directChroma(v);
    b.sum+=ycc;
    b.squares+=ycc*ycc;
    b.count++;
}
void directNeighborhood(GpuCamera cam,uint2 px,Receiver s,int stride,
                        out Neighborhood diffuse,out Neighborhood specular) {
    diffuse=specular=(Neighborhood)0;
    // Same subpixel in each adjacent cell. A 3x3 footprint at pixel
    // spacing one would count the same four shadow rays up to four times.
    [loop]for(int k=0;k<9;k++){
        int2 tap=int2(px)+int2(k%3-1,k/3-1)*stride;
        if(any(tap<0)||any(tap>=int2(cam.screen_and_counts.xy)))continue;
        DirectSignal a=((DirectSignal*)pc.source)[indexOf(cam,uint2(tap))];
        if(a.quality==0)continue;
        if(k!=4) {
            float4 m=gTextures[pc.motion].Load(int3(tap,0));
            if(m.w!=s.motion.w || abs(m.z-s.motion.z)>max(0.05,s.motion.z*0.06))continue;
            float3 n;float roughness,alpha;bool voxel;
            if(!unpackGbufNormal(gTextures[pc.normal].Load(int3(tap,0)),n,roughness,voxel,alpha) ||
                dot(s.n,n)<0.94 || abs(roughness-s.roughness)>0.12)continue;
        }
        includeLobe(diffuse,unpackRadiance(a.diffuse));
        includeLobe(specular,unpackRadiance(a.specular));
    }
}
void resolveDirectLobe(Neighborhood region,float limit,float3 value,
                       inout float3 prior,inout float2 moments,inout float age,out float trust) {
    float3 avg=region.sum/region.count;
    float3 sigma=sqrt(max(0,region.squares/region.count-avg*avg));
    float3 radius=sigma*(1+3*saturate((4-limit)*0.5));
    float3 current=directChroma(value);
    float3 before=directChroma(prior);
    float3 fixed=clamp(before,min(current,avg-radius),max(current,avg+radius));
    trust=saturate(1-length((before-fixed)/max(0.1,radius)));
    float3 bounded=max(0,directColor(lerp(fixed,before,trust)));
    age=min(age+1,min(limit,lerp(4.0,12.0,trust)));
    prior=lerp(bounded,value,1.0/age);
    moments=lerp(moments,directMoments(value),1.0/age);
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_direct(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=id.xy;
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    if(i==0)stampSignal(cam,directStamp(cam,pc.current),pc.sampleStride);
    DirectSignal raw=((DirectSignal*)pc.source)[i];
    DirectRecord* output=(DirectRecord*)pc.current;
    Receiver s;
    if(raw.quality==0 || !receiver(cam,px,s)){
        output[i]=(DirectRecord)0;
        return;
    }
    s.lighting=mixBits(localRevision(cam,s.p)^cam.surfaceEpoch^
        (cam.camera_flags&CAMERA_FLAG_LOCAL_SHADOW))>>18;
    DirectHistory a;
    bool valid=gatherDirect(cam,px,s,a);
    float3 d=unpackRadiance(raw.diffuse),v=unpackRadiance(raw.specular);
    float limit=maxDirectFrames(raw);
    float2 trust=0;
    Neighborhood diffuse,specular;
    directNeighborhood(cam,px,s,int(pc.sampleStride),diffuse,specular);
    if(valid){
        resolveDirectLobe(diffuse,limit,d,a.d,a.md,a.ages.x,trust.x);
        resolveDirectLobe(specular,limit,v,a.s,a.ms,a.ages.y,trust.y);
    } else {
        // A disocclusion needs spatial variance until its own time
        // series has enough observations. Protect narrow specular peaks.
        a.ages=1;
        float variation=saturate((limit-2.0)/2);
        a.d=lerp(d,max(0,directColor(diffuse.sum/diffuse.count)),variation);
        a.s=lerp(v,max(0,directColor(specular.sum/specular.count)),variation*smoothstep(0.10,0.26,s.roughness));
        a.md=directMoments(a.d);
        a.ms=directMoments(a.s);
        float md=diffuse.sum.x/diffuse.count,ms=specular.sum.x/specular.count;
        a.md.y+=max(0,diffuse.squares.x/diffuse.count-md*md);
        a.ms.y+=max(0,specular.squares.x/specular.count-ms*ms);
    }
    DirectRecord result;
    result.color=uint2(packRadiance(a.d),packRadiance(a.s));
    result.moments=uint2(storeMoments(a.md),storeMoments(a.ms));
    result.receiver=guide(s,1);
    result.ages=packPair(a.ages);
    uint2 t=uint2(round(trust*255));
    result.support=t.x|(t.y<<8)|(uint(round(s.roughness*255))<<24);
    output[i]=result;
}

// History confidence spread locates unstable penumbrae even when their
// temporal luminance moments happen to agree.
float2 confidenceSpread(GpuCamera cam,uint2 px) {
    float2 sum=0,squares=0;
    float count=0;
    [unroll]for(int k=0;k<9;k++) {
        uint i=neighbor(cam,px,int2(k%3-1,k/3-1));
        DirectRecord a=((DirectRecord*)pc.current)[i];
        if(a.receiver.x==0)continue;
        float2 t=float2(uint2(a.support,a.support>>8)&255u)/255;
        sum+=t;
        squares+=t*t;
        count++;
    }
    return sqrt(max(0,squares/count-(sum/count)*(sum/count)));
}
struct DirectFilter {
    float3 energy;
    float weight;
    float y;
};
DirectFilter startDirectFilter(float3 center) {
    DirectFilter f={center,1.0,lightLuma(center)};
    return f;
}
void filterDirectTap(inout DirectFilter f,float3 color,float geometry,float sigma,float cold){
    float y=lightLuma(color);
    // Very young histories have no reliable temporal luminance range.
    float w=geometry*exp2(-(1-cold)*abs(y-f.y)/max(0.001,sigma));
    w/=1+cold*max(0.0,y-f.y-4.0*sigma);
    f.energy+=color*w;
    f.weight+=w;
}
float2 directOffset(float2 seed,uint k,uint count) {
    float angle=6.2831853*frac(seed.x+float(k)*0.61803399);
    float radius=8*sqrt((float(k)+seed.y)/count);
    return float2(cos(angle),sin(angle))*radius;
}
float3 spatialResolve(GpuCamera cam,uint2 px,DirectRecord c,float limit) {
    float3 d=unpackRadiance(c.color.x),s=unpackRadiance(c.color.y);
    float2 dm=readMoments(c.moments.x),sm=readMoments(c.moments.y);
    float2 cold=saturate(1-(unpackPair(c.ages)-1)/min(2.0,limit-1));
    float2 mean=float2(dm.x,sm.x);
    float2 sigma=sqrt(max(0,float2(dm.y,sm.y)-mean*mean));
    sigma.x*=1+cold.x;
    float2 relative=sigma/max(mean,0.1);
    bool2 unstable=confidenceSpread(cam,px)>0.15;
    bool diffuse=cold.x>0.01 ? relative.x>0.2 :
        ((relative.x>0.5 && limit>=8) || unstable.x);
    bool specular=cold.y>0.01 ? relative.y>0.2 && limit>=4 && (c.support>>24)>90u :
        ((relative.y>0.5 && limit>=8) || unstable.y);
    if(!diffuse && !specular)return d+s;
    float3 p;
    if(!reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,p))return d+s;
    float depth=max(0.001,unpackPair(c.receiver.x).x);
    float3 n=previousNormal(c.receiver.y);
    float rough=float(c.support>>24)/255;
    float lobe=max(0.025,rough*rough*0.95);
    uint count=any(cold>0.01)?8u:4u;
    DirectFilter a=startDirectFilter(d),b=startDirectFilter(s);
    float2 seed=blueSample(pc.noise,px,cam.screen_and_counts.w);
    [loop]for(uint k=0;k<count;k++){
        int2 q=int2(px)+int2(round(directOffset(seed,k,count)));
        if(any(q<0) || any(q>=int2(cam.screen_and_counts.xy)) || all(q==int2(px)))continue;
        DirectRecord other=((DirectRecord*)pc.current)[indexOf(cam,uint2(q))];
        if(other.receiver.x==0 || ((other.receiver.x^c.receiver.x)&0x7ff0000u)!=0)continue;
        float3 hit;
        if(!reconstructWorldPosFromVis64(cam,pc.vis,uint2(q),cam.screen_and_counts.xy,hit))continue;
        float3 m=previousNormal(other.receiver.y);
        float3 delta=hit-p;
        float error=max(abs(dot(delta,n)),abs(dot(delta,m)))/depth;
        float w=exp2(-20000*error*error);
        float angle=sqrt(max(0,2-2*dot(n,m)));
        if(diffuse)filterDirectTap(a,unpackRadiance(other.color.x),w*saturate(1-angle),sigma.x,cold.x);
        if(specular && abs(float(other.support>>24)/255-rough)<0.08)
            filterDirectTap(b,unpackRadiance(other.color.y),w*saturate(1-angle/lobe),sigma.y,cold.y);
    }
    return a.energy/a.weight+b.energy/b.weight;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_direct_spatial(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 px=id.xy;
    if(any(px>=cam.screen_and_counts.xy))return;
    uint i=indexOf(cam,px);
    DirectRecord record=((DirectRecord*)pc.current)[i];
    if(record.receiver.x==0)return;
    DirectSignal raw=((DirectSignal*)pc.source)[i];
    float3 filtered=spatialResolve(cam,px,record,maxDirectFrames(raw));
    float3 before=unpackRadiance(raw.diffuse)+unpackRadiance(raw.specular);
    // Apply a delta only. Sun, analytic lights and emissive surfaces
    // never enter either of the two filters.
    float4 direct=gStorageImages[pc.image][px];
    direct.rgb=max(0,direct.rgb+(filtered-before));
    gStorageImages[pc.image][px]=direct;
}
