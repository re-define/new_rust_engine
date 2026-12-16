import common;
#include "camera_response.slang"
#include "bsdf.slang"
#include "light_sampling.slang"
#include "world_cache.slang"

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
}
