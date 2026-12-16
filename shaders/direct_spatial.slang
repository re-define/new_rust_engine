// Full enumeration stores visibility bounds here instead of moments.
// Reject it before reading the stochastic format, including at edges.
bool compatibleDirectTap(DirectRecord a,DirectRecord b) {
    return b.receiver.x!=0 && (b.support&VISIBILITY_RECORD)==0 &&
           ((a.receiver.x^b.receiver.x)&0x7ff0000u)==0;
}

// The first two observations have too little temporal support. Estimate
// variance from Gaussian-weighted 5x5 first and second moments for those
// lobes only. Warm pixels need only the adjacent confidence spread.
float2 spatialStatistics(GpuCamera cam,uint2 px,DirectRecord center,float2 cold,
                         out float2 mean,out float2 sigma) {
    float2 sum=0,squares=0;
    float count=0,weight=0;
    float4 pooled=0;
    bool young=any(cold>0.01);
    int radius=young?2:1;
    [loop]for(int y=-radius;y<=radius;y++) {
        [loop]for(int x=-radius;x<=radius;x++) {
            int2 tap=int2(px)+int2(x,y);
            if(any(uint2(tap)>=cam.screen_and_counts.xy))continue;
            DirectRecord v=((DirectRecord*)pc.current)[indexOf(cam,uint2(tap))];
            if(!compatibleDirectTap(center,v))continue;
            float2 t=float2(uint2(v.support,v.support>>8)&255u)/255;
            sum+=t;
            squares+=t*t;
            count++;
            if(young) {
                float w=exp2((-2.0/9.0)*(x*x+y*y));
                pooled+=float4(readMoments(v.moments.x),readMoments(v.moments.y))*w;
                weight+=w;
            }
        }
    }
    float4 moments=float4(readMoments(center.moments.x),readMoments(center.moments.y));
    if(young)moments=select(cold.xxyy>0.01,pooled/weight,moments);
    mean=moments.xz;
    sigma=sqrt(max(0,moments.yw-mean*mean))*float2(cold.x>0.01?2.0:1.0,1.0);
    // The stochastic center always contributes with unit weight.
    float2 trust=sum/count;
    return sqrt(max(0,squares/count-trust*trust));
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
void filterDirectTap(inout DirectFilter f,float3 color,float geometry,float sigma){
    float y=lightLuma(color);
    float w=geometry*exp2(-abs(y-f.y)/max(0.001,sigma));
    f.energy+=color*w;
    f.weight+=w;
}
float2 directOffset(float2 seed,uint k,uint count) {
    float angle=6.2831853*frac(seed.x+float(k)*0.61803399);
    float radius=8*sqrt((float(k)+seed.y)/count);
    return float2(cos(angle),sin(angle))*radius;
}
float3 spatialResolve(GpuCamera cam,uint2 px,DirectRecord c,float limit,out float3 diffuseResult) {
    float3 d=unpackRadiance(c.color.x),s=unpackRadiance(c.color.y);
    diffuseResult=d;
    float2 cold=saturate(1-(unpackPair(c.ages)-1)/min(2.0,limit-1));
    float2 mean,sigma;
    bool2 unstable=spatialStatistics(cam,px,c,cold,mean,sigma)>0.15;
    float2 relative=sigma/max(mean,0.1);
    bool filter=limit>=8 || any(unstable);
    bool diffuse=cold.x>0.01?relative.x>0.2:filter && (relative.x>0.5 || unstable.x);
    bool specular=cold.y>0.01?relative.y>0.2 && limit>=4:filter && (relative.y>0.5 || unstable.y);
    if(!diffuse && !specular)return d+s;
    float3 p;
    if(!reconstructWorldPosFromVis64(cam,pc.vis,px,cam.screen_and_counts.xy,p))return d+s;
    float depth=max(0.001,unpackPair(c.receiver.x).x);
    float3 n=previousNormal(c.receiver.y);
    float rough=float(c.support>>24)/255;
    float lobe=min(1.5708,(0.01+rough*rough*0.95)*(1+cold.y));
    uint count=4u+uint(round(4*max(cold.x,cold.y)));
    DirectFilter a=startDirectFilter(d),b=startDirectFilter(s);
    // Full-resolution light selection also indexes the mask with px.
    float2 seed=blueSample(pc.noise,px+uint2(NOISE_TILE_SIDE/2,0),cam.screen_and_counts.w);
    [loop]for(uint k=0;k<count;k++){
        int2 q=int2(px)+int2(round(directOffset(seed,k,count)));
        if(any(q<0) || any(q>=int2(cam.screen_and_counts.xy)) || all(q==int2(px)))continue;
        DirectRecord other=((DirectRecord*)pc.current)[indexOf(cam,uint2(q))];
        if(!compatibleDirectTap(c,other))continue;
        float3 hit;
        if(!reconstructWorldPosFromVis64(cam,pc.vis,uint2(q),cam.screen_and_counts.xy,hit))continue;
        float3 m=previousNormal(other.receiver.y);
        float3 delta=hit-p;
        float error=max(abs(dot(delta,n)),abs(dot(delta,m)))/depth;
        float w=exp2(-10000*error*error);
        float angle=sqrt(max(0,2-2*dot(n,m)));
        if(diffuse)filterDirectTap(a,unpackRadiance(other.color.x),w*saturate(1-angle),sigma.x);
        if(specular && abs(float(other.support>>24)/255-rough)<0.08)
            filterDirectTap(b,unpackRadiance(other.color.y),w*saturate(1-angle/lobe),sigma.y);
    }
    diffuseResult=a.energy/a.weight;
    return diffuseResult+b.energy/b.weight;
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
    float3 diffuse=unpackRadiance(record.color.x);
    float3 filtered;
    if(visibilityOnly(raw))filtered=diffuse+unpackRadiance(record.color.y);
    else filtered=spatialResolve(cam,px,record,maxDirectFrames(raw),diffuse);
    if(pc.exitance!=0) {
        uint* dst=(uint*)pc.exitance;
        float3 exact=max(0,unpackRadiance(dst[i])-unpackRadiance(raw.diffuse));
        dst[i]=packRadiance(exact+diffuse);
    }
    float3 before=unpackRadiance(raw.diffuse)+unpackRadiance(raw.specular);
    // Apply a delta only. Sun, analytic lights and emissive surfaces
    // never enter either of the two filters.
    float4 direct=gStorageImages[pc.image][px];
    direct.rgb=max(0,direct.rgb+(filtered-before));
    gStorageImages[pc.image][px]=direct;
}
