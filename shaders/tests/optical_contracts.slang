import common;
#include "camera_response.slang"
#include "bsdf.slang"
#include "dielectric.slang"
#include "air_segment.slang"
#include "light_sampling.slang"
#include "world_cache.slang"
#include "light_reservoir.slang"

struct TestPush { uint64_t output; };
[[vk::push_constant]] ConstantBuffer<TestPush> pc;

[shader("compute")]
[numthreads(1,1,1)]
void main() {
    uint* r=(uint*)pc.output;
    GpuCamera cam=(GpuCamera)0;
    cam.cacheAnchor=int3(16777222,-20000000,943596);
    cam.cacheFraction=float3(3.75,0.25,0.125);
    cam.screen_and_counts.w=29;
    float3 p=float3(1.3,1.4,-0.21);
    float3 up=float3(0,1,0);
    SurfaceRecord a=makeSurface(cam,p,up,37,0.6,0);
    SurfaceRecord b=makeSurface(cam,p,-up,37,0.6,0);
    r[0]=cellSlot(a)!=cellSlot(b) && !sameSurface(cam,a,b);
    GpuCamera next=cam;
    next.cacheAnchor.x++;
    next.cacheFraction.x=0.25;
    b=makeSurface(next,p-float3(0.5,0,0),up,37,0.6,0);
    r[1]=cellSlot(a)==cellSlot(b) && sameSurface(cam,a,b);
    r[2]=distance(recordPosition(cam,a),p)<0.001;
    b.revision++;
    r[3]=!sameSurface(cam,a,b);
    b=a;b.emission=packRadiance(float3(6,0,0));
    r[4]=!sameSurface(cam,a,b);
    b=a;a.cell=int3(95,0,0);b.cell=int3(208,0,0);
    r[5]=cellSlot(a)==cellSlot(b) && !sameSurface(cam,a,b);
    RadianceRecord old=(RadianceRecord)0;
    old.samples=2;old.frame=23;old.lifetime=6;
    r[6]=alive(cam,old);
    old.frame--;
    r[7]=!alive(cam,old);
    GpuMaterial m=(GpuMaterial)0;
    m.coat=float4(1,0.15,0,1.5);
    Lobes l=lobes(m,float3(1,0,0));
    r[8]=abs(l.f0-0.04)<0.00001;
    r[9]=abs(coatTransmission(l,0))<0.00001 && abs(coatTransmission(l,1)-0.96)<0.00001;
    r[10]=all(isfinite(baseF0(l,1,1))) && specularOcclusion(1,1,0.08)==1;
    float3 hdr=float3(16,0.5,0.125);
    r[11]=all(abs(unpackRadiance(packRadiance(hdr))-hdr)<0.001);
    GpuLight lamp=(GpuLight)0;
    lamp.pos_and_range.w=4;
    r[12]=isfinite(localAttenuation(lamp,1,0)) && localAttenuation(lamp,1,16)==0;
    r[13]=all(abs(offsetSurface(0,up,-up)+up*0.012)<0.00001);
    r[14]=sizeof(SurfaceRecord)==32 && sizeof(RadianceRecord)==32;
    r[15]=sizeof(Observation)==64 && sizeof(GpuMaterial)==208 && sizeof(GpuVoxelCell)==24;
    float3 scene=float3(0.15,3.0,16.0);
    r[16]=all(abs(exposeScene(scene,-1.0)*2.0-exposeScene(scene,0.0))<0.00001);
    r[17]=luminanceBin(float3(asfloat(0x7f800000u)))==0 && luminanceBin(float3(asfloat(0x7fc00000u)))==0
        && luminanceBin(0)==0 && luminanceBin(1)>0 && luminanceBin(63000)==63;
    float ev=adaptTo(0,2,1.0/60.0,false);
    r[18]=abs(adaptTo(ev,2,1.0/60.0,false)-adaptTo(0,2,1.0/30.0,false))<0.00001;
    r[19]=adaptTo(1,-1,0,true)==-1 && adaptTo(1,-1,0,false)==1;
    float3 incoming=normalize(float3(0.81,-0.3,0));
    Interface equal=dielectric(incoming,up,1);
    r[20]=all(abs(equal.direction-incoming)<0.00001) && abs(equal.transmit-1)<0.00001;
    Interface normal=dielectric(-up,up,1.0/1.5);
    r[21]=abs(normal.transmit-0.96)<0.00001 && length(normal.direction+up)<0.00001;
    Interface enter=dielectric(incoming,up,1.0/1.5);
    Interface leave=dielectric(enter.direction,up,1.5);
    r[22]=!leave.internal && abs(leave.transmit-enter.transmit)<0.00001 &&
          length(leave.direction-incoming)<0.00001 && enter.transmit<normal.transmit;
    Interface tir=dielectric(incoming,up,1.5);
    r[23]=tir.internal && tir.transmit==0 && dot(tir.direction,up)>0 && abs(length(tir.direction)-1)<0.00001;
    float3 sigma=float3(0,0.69314718,1.38629436);
    r[24]=all(abs(beerLambert(sigma,1)-float3(1,0.5,0.25))<0.00001);
    r[25]=all(abs(beerLambert(sigma,0.1)*beerLambert(sigma,0.2)-beerLambert(sigma,0.3))<0.00001);
    float3 slab=slabOffset(enter.direction,up,0.008);
    r[26]=length(slab)>0.008 && abs(slab.y+0.008)<0.00001;
    r[27]=sizeof(GpuAtmosphereParams)==144 && sizeof(GpuCamera)==848;
    r[28]=all(cloudInterval(30,0.5,500,float2(100,50))==float2(140,240));
    r[29]=all(cloudInterval(220,-1,500,float2(100,50))==float2(70,120))
        && all(cloudInterval(125,1,10,float2(100,50))==float2(0,10));
    r[30]=all(cloudInterval(100,0,20,float2(100,50))==float2(0,20))
        && all(cloudInterval(95,0,20,float2(100,50))==0);
    r[31]=abs(verticalDepth(10,0,0.02,50,0.3,40)-0.8)<0.00001;
    r[32]=abs(verticalDepth(10,0.1,0.1,5,1,15)-(0.5+1-exp(-1.0)))<0.00001;
    float4 start=airTransfer(0.8,0.1);
    float4 end=airTransfer(0.15,0.35);
    r[33]=all(abs(throughAir(appendAir(start,end),hdr)-throughAir(start,throughAir(end,hdr)))<0.00001);
    r[34]=all(abs(appendAir(airTransfer(0.15,0.04),end)-airTransfer(0.15,0.39))<0.00001);
    r[35]=all(throughAir(airTransfer(5,0),hdr)==hdr) && diskResponse(0.5,0.01,0.001)==0;
    r[36]=abs(diskResponse(0,0.01,0.0001)/diskResponse(0,0.02,0.0001)-4)<0.002;
    r[37]=resolveChange(2,1,1,0,0)==0 && resolveChange(1,8,1,0,0)==0;
    r[38]=resolveChange(2,9,float3(0.5,0.2,0.1),0,0.6)==0;
    r[39]=resolveChange(2,9,float3(0.5,0.2,0.1),0,0.2)==1;
    LightSampleSet set=(LightSampleSet)0;
    [unroll] for(uint i=0;i<4;++i) considerLight(set,i,1+i,0.9);
    r[40]=all(set.id==uint4(3,2,1,0)) && all(set.mass==set.total);
    considerLight(set,4,3,0.1);
    float weight;
    uint id=popLight(set,weight);
    r[41]=id==4 && abs(weight-4.0/3.0)<0.0001;
    VisibilityGuide blind=(VisibilityGuide)0;
    VisibilityGuide seen=(VisibilityGuide)0;
    [unroll] for(uint k=0;k<8;++k) {
        observeLight(blind,k*17,false);
        observeLight(seen,k*17,true);
    }
    r[42]=visibilityChanged(seen,blind) && visibilityChanged(blind,seen);
    r[43]=!visibilityChanged(blind,blind) && !visibilityChanged((VisibilityGuide)0,seen);
    r[44]=guideWeight(blind,0)>0 && guideWeight(blind,0)<guideWeight(blind,1)
       && guideWeight(blind,1)<guideWeight(seen,0);
    observeLight(blind,128,true);
    r[45]=guideWeight(blind,0)==1 && sizeof(VisibilityGuide)==32;
    // Even a previously blocked candidate above a quarter of the
    // unguided mass retains a guaranteed test. Weights on the two
    // merged strata must include the discarded representative.
    LightSampleSet picked=(LightSampleSet)0;
    DominantLight best=(DominantLight)0;
    [unroll] for(uint j=0;j<4;++j) offerLight(picked,best,j,1,1,0.5);
    offerLight(picked,best,9,2,0.12,0.9);
    finishLights(picked,best,0.1);
    r[46]=picked.id.w==9 && picked.mass.w==picked.total.w &&
          picked.total.z==2 && picked.mass.z==1 && picked.id.z==1;
    // The ordinary path must retain all four live candidates and never
    // scale a lone sample, even if the strongest light arrived first.
    picked=(LightSampleSet)0;
    best=(DominantLight)0;
    [unroll] for(uint j=0;j<4;++j) offerLight(picked,best,j,4-j,0.6,0.9);
    finishLights(picked,best,0.9);
    r[47]=all(picked.id==uint4(0,3,2,1)) && all(picked.mass==picked.total);
    picked=(LightSampleSet)0;
    best=(DominantLight)0;
    [unroll] for(uint j=0;j<5;++j) offerLight(picked,best,j,1,1,0.9);
    finishLights(picked,best,0.9);
    r[48]=all(picked.mass==1) && all(picked.total==float4(2,1,1,1)) && picked.id.x==1;
}
