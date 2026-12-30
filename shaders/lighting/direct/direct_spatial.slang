// Confidence variance and the first two luminance moments have different
// purposes. Young pixels estimate variance spatially. Established pixels
// use temporal moments and look for disagreement in history acceptance.
struct FilterTap {
    uint2 moments;
    uint confidence;
};
groupshared FilterTap spatialTile[CACHE_TEXELS];
groupshared float2 sDisk8[4][8];

float2 confidenceDeviation(uint index) {
    float2 sum=0,sum2=0;
    [unroll]for(int j=-2;j<=2;j++) {
        [unroll]for(int i=-2;i<=2;i++) {
            if(abs(i)+abs(j)==4 || (i==0 && j==0))continue;
            float2 v=unpackPair(spatialTile[index+j*CACHE_EDGE+i].confidence);
            sum+=v;
            sum2+=v*v;
        }
    }
    float2 mean=sum/20.;
    return sqrt(max(0,sum2/20.-mean*mean));
}
float4 spatialMoments(uint index) {
    float4 sum=0;
    float wsum=0;
    [unroll]for(int j=-2;j<=2;j++) {
        [unroll]for(int i=-2;i<=2;i++) {
            uint2 data=spatialTile[index+j*CACHE_EDGE+i].moments;
            float w=exp2(-2.*float(i*i+j*j)/9.);
            sum+=w*float4(readMoments(data.x),readMoments(data.y));
            wsum+=w;
        }
    }
    return sum/wsum;
}
void filterLobes(GpuCamera cam,uint2 px,uint center,Receiver s,DirectRecord r,
                 inout float3 diffuse,inout float3 specular) {
    float2 support=unpackPair(r.support);
    float frames=maxDirectFrames(support.y);
    float ramp=min(2.,round(frames*8.)/8.-1);
    float disocclusion=1-saturate((support.x-1)/max(1.,ramp));
    bool young=disocclusion>0.01;
    bool2 noisy=false;
    if(!young) {
        noisy=confidenceDeviation(center)>0.15;
        if(frames<8 && !any(noisy))return;
    }
    float4 moments=young?spatialMoments(center):
        float4(readMoments(r.moments.x),readMoments(r.moments.y));
    float exposure=lightingExposure(cam,pc.exposure,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    float2 sigma=sqrt(max(0,moments.yw-moments.xz*moments.xz));
    if(young)sigma*=MEGA_QUALITY.disocclusionScale;
    float2 cv=sigma/max(moments.xz,0.1/exposure);
    bool2 active;
    active.x=young?cv.x>0.2:(cv.x>0.5 || noisy.x);
    active.y=young?(cv.y>0.2 && frames>=4):(cv.y>0.5 || noisy.y);
    if(!any(active))return;
    uint count=uint(round(MEGA_QUALITY.spatialSamples*(1+disocclusion)));
    uint parity=(px.x&1u)|((px.y&1u)<<1u);
    bool useTable=(count==8u);
    uint2 seed=useTable?uint2(0u):uint2(pcg16(uint3(px&1u,cam.screen_and_counts.w)).xy*65536.);
    float halfAngle=min(1.5707963,(atan(3*s.rough*s.rough)+0.01)*(1+disocclusion));
    float cosMaxAngle=cos(max(active.x?1.0:0.0,active.y?halfAngle:0.0));
    float3 sumD=diffuse,sumS=specular;
    float2 total=1;
    float2 y=float2(lightLuma(diffuse),lightLuma(specular));
    float2 invStd=rcp(max(sigma,0.001/exposure));
    uint2 size=cam.screen_and_counts.xy;
    DirectRecord* records=(DirectRecord*)pc.current;
    // Factor view-space `dot(qView - sView, sNView) / s.depth` into 3 scalar constants per pixel.
    float3 sView=mul((float3x3)cam.view,s.p);
    float3 sNView=mul((float3x3)cam.view,s.n);
    float invDepth=rcp(s.depth);
    float2 invProj=rcp(float2(cam.proj[0][0],cam.proj[1][1]));
    float2 cXY=sNView.xy*invProj*invDepth;
    float cZ=-sNView.z*invDepth;
    float cBias=-dot(sView,sNView)*invDepth;
    float2 invSize2=2.0/float2(size);
    float2 ndcBias=cam.jitter_and_flags.xy-1.0;
    [loop]for(uint k=0;k<count;k++) {
        float2 offset=useTable?sDisk8[parity][k]:(8.0*concentricDisk(hammersley16(k,count,seed)));
        int2 q=int2(floor(float2(px)+offset+0.5));
        if(any(q<0) || any(q>=int2(size)))continue;
        DirectRecord tap=records[indexOf(size,uint2(q))];
        if(tap.receiver.x==0)continue;
        float qDepth=unpackPair(tap.receiver.x).x;
        if(qDepth<=1e-4)continue;
        float2 qNdc=(float2(q)+0.5)*invSize2+ndcBias;
        float dz=qDepth*(dot(qNdc,cXY)+cZ)+cBias;
        float dz2=10000.0*dz*dz;
        if(dz2>18.0)continue; // exp2(-18) < 4e-6
        float ndot=dot(s.n,previousNormal(tap.receiver.y));
        if(ndot<=cosMaxAngle)continue;
        float angle=acos(saturate(ndot));
        float2 normalWeight=saturate(1-angle/float2(1,halfAngle));
        float3 d=unpackRadiance(tap.color.x),v=unpackRadiance(tap.color.y);
        float2 delta=abs(y-float2(lightLuma(d),lightLuma(v)));
        float2 w=normalWeight*exp2(-dz2-delta*invStd);
        w=select(active,w,0.);
        sumD+=w.x*d;
        sumS+=w.y*v;
        total+=w;
    }
    diffuse=sumD/total.x;
    specular=sumS/total.y;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_direct_spatial(uint3 gid:SV_GroupID,uint3 tid:SV_GroupThreadID,uint lane:SV_GroupIndex) {
    if (pc.stride == 0u) return;
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    DirectRecord* history=(DirectRecord*)pc.current;
    // Precompute the 4x8 `count == 8` concentricDisk offsets once per workgroup (eliminates 7.4M sin/cos!).
    if (lane < 32u) {
        uint parity = lane >> 3u;
        uint k = lane & 7u;
        uint2 seed = uint2(pcg16(uint3(parity & 1u, parity >> 1u, cam.screen_and_counts.w)).xy * 65536.0);
        sDisk8[parity][k] = 8.0 * concentricDisk(hammersley16(k, 8u, seed));
    }
    [loop]for(uint k=lane;k<CACHE_TEXELS;k+=64u) {
        int2 q=int2(gid.xy*8u+uint2(k%CACHE_EDGE,k/CACHE_EDGE))-2;
        DirectRecord a=history[indexOf(size,uint2(clamp(q,0,int2(size)-1)))];
        bool valid=all(q>=0) && all(q<int2(size)) && a.receiver.x!=0u;
        FilterTap tap={valid?a.moments:uint2(0u),valid?a.confidence:packPair(float2(1))};
        spatialTile[k]=tap;
    }
    GroupMemoryBarrierWithGroupSync();
    uint2 px=gid.xy*8u+tid.xy;
    if(any(px>=size))return;
    uint index=indexOf(size,px);
    DirectRecord r=history[index];
    Receiver s;
    if(r.receiver.x==0u || !receiver(cam,px,s))return;
    float3 diffuse=unpackRadiance(r.color.x),specular=unpackRadiance(r.color.y);
    filterLobes(cam,px,tid.x+2+(tid.y+2)*CACHE_EDGE,s,r,diffuse,specular);
    float3 albedo;
    uint shading;
    float metal;
    unpackGbufAlbedo(gTextures[pc.gbuf&65535].Load(int3(px,0)),albedo,shading,metal);
    float3 env=layerSpecular(pixelLobes(cam,px),albedo,metal,s.noV,s.rough,pc.brdf);
    Modulation m=directFactors(albedo,metal,env);
    diffuse*=m.diffuse;
    specular*=m.specular;
    if(pc.exitance!=0) {
        uint* dst=(uint*)pc.exitance;
        dst[index]=packRadiance(unpackRadiance(dst[index])+diffuse);
    }
    float4 direct=gStorageImages[pc.io_slot][px];
    direct.rgb+=diffuse+specular;
    gStorageImages[pc.io_slot][px]=direct;
}
