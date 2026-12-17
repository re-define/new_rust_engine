import common;
#include "camera_response.slang"
#include "bsdf.slang"
#include "dielectric.slang"
#include "air_segment.slang"
#include "sampling/sequence.slang"
#include "sampling/microfacet.slang"
#include "sampling/ray_origin.slang"
#include "world_cache.slang"
#include "world_cache_write.slang"
#include "world_path.slang"
#include "sampling/reservoir.slang"
#include "light_proposal.slang"
#include "light_screen_guide.slang"
#include "light_packet.slang"
#include "direct_signal.slang"

#include "probe_support.slang"
#include "sampling/validation.slang"
#include "sampling/irradiance.slang"
#include "probe_directions.slang"
#include "sampling/distribution.slang"
#include "sampling/budget.slang"
#include "radiance_cache.slang"
#include "world_guide.slang"
#include "reconstruction_guides.slang"
#include "reflection_filter.slang"
#include "tests/sampling_contracts.slang"
struct TestPush { uint64_t output; };
[[vk::push_constant]] ConstantBuffer<TestPush> pc;

[shader("compute")]
[numthreads(1,1,1)]
void main(uint3 thread:SV_DispatchThreadID) {
    uint* r=(uint*)pc.output;
    GpuCamera cam=(GpuCamera)0;
    cam.cacheAnchor=int3(16777222,-20000000,943596);
    cam.cacheFraction=float3(3.75,0.25,0.125);
    cam.screen_and_counts.w=29;
    float3 p=float3(1.3,1.4,-0.21);
    float3 up=float3(0,1,0);
    SurfaceRecord a=makeSurface(cam,p,up,37,0.6,0);
    SurfaceRecord b=makeSurface(cam,p,-up,37,0.6,0);
    r[0]=worldKey(a)!=worldKey(b) && !sameSurface(a,b);
    GpuCamera next=cam;
    next.cacheAnchor.x++;
    next.cacheFraction.x=0.25;
    b=makeSurface(next,p-float3(0.5,0,0),up,37,0.6,0);
    r[1]=worldKey(a)==worldKey(b) && sameSurface(a,b);
    r[2]=distance(recordPosition(cam,a),p)<0.001;
    b.revision++;
    r[3]=!sameSurface(a,b);
    b=a;b.emission=packRadiance(float3(6,0,0));
    r[4]=!sameSurface(a,b);
    // Low eight bits repeat every 256 cells. Full position still rejects.
    SurfaceRecord left=a,right=a;
    left.cell=int3(1,2,3);
    right.cell=int3(257,2,3);
    r[5]=worldKey(left)==worldKey(right) && !sameSurface(left,right);
    RadianceRecord old=(RadianceRecord)0;
    old.samples=2;old.frame=23;
    r[6]=keepWorldRecord(cam,old,6u);
    old.frame--;
    r[7]=!keepWorldRecord(cam,old,6u);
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
    r[15]=sizeof(WorldVertex)==48 && sizeof(WorldSum)==STRIDE_WC_SUM && sizeof(GpuMaterial)==208 && sizeof(GpuVoxelCell)==24;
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
    StratifiedCdf4 set=stratifiedCdf4(0.5);
    appendMass(set,5,1);
    appendMass(set,8,1);
    r[40]=all(set.id==uint4(5,5,8,8)) && all(set.mass==1) && set.total==2;
    r[41]=all(abs(set.coordinate-float4(.25,.75,.25,.75))<1e-5);
    VisibilityGuide blind=(VisibilityGuide)0;
    VisibilityGuide seen=(VisibilityGuide)0;
    [unroll] for(uint k=0;k<8;++k) {
        observeLight(blind,k*17,false);
        observeLight(seen,k*17,true);
    }
    r[42]=visibilityChanged(seen,blind) && visibilityChanged(blind,seen);
    r[43]=!visibilityChanged(blind,blind) && !visibilityChanged((VisibilityGuide)0,seen);
    r[44]=guideWeight(blind,0)>0 && guideWeight(blind,0)<guideWeight(blind,1)
       && guideWeight(blind,1)<guideWeight(seen,0)
       && guideWeight(blind,0,0)==1 && guideWeight(blind,0,1e-4)>guideWeight(blind,0)
       && abs(guideWeight(blind,0)-0.1)<1.e-6 && abs(guideWeight(blind,1)-0.4)<1.e-6;
    observeLight(blind,128,true);
    r[45]=guideWeight(blind,0)==1 && sizeof(VisibilityGuide)==32;
    // Keep a dominant key visible to the sampler even with stale guidance.
    LightProposal picked=initProposal(0.5);
    [unroll] for(uint j=0;j<4;++j) offerLight(picked,j,1,1);
    offerLight(picked,9,2,0.12);
    SelectedLights sel=finishLights(picked,0.9);
    r[46]=sel.id.w==9 && sel.weight.w==1 && all(abs(sel.weight.xyz-4.0/3.0)<1e-5);
    picked=initProposal(0.5);
    [unroll] for(uint j=0;j<4;++j) offerLight(picked,j,4-j,0.6);
    sel=finishLights(picked,0.9);
    r[47]=all(sel.id==uint4(0,1,2,3)) && all(sel.weight==1);
    picked=initProposal(0.5);
    [unroll] for(uint j=0;j<5;++j) offerLight(picked,j,1,1);
    sel=finishLights(picked,0.9);
    r[48]=all(abs(sel.weight-1.25)<1e-5);
    r[49]=cacheFace(float3(1,0,0))==0 && cacheFace(float3(-1,0,0))==1 &&
          cacheFace(up)==2 && cacheFace(-up)==3 &&
          cacheFace(float3(0,0,1))==4 && cacheFace(float3(0,0,-1))==5;
    SurfaceRecord parent=moveToLevel(cam,a,p,1u);
    r[50]=distance(recordPosition(cam,parent),p)<0.002 && !sameSurface(a,parent);
    uint3 merged=quantizeWorldLight(float3(1,0.5,0.25))+3u*quantizeWorldLight(float3(3,0.5,0.25));
    r[51]=all(meanWorldLight(merged,4u)==float3(2.5,0.5,0.25));
    r[52]=all(limitRadiance(float3(64,12,-2))==float3(32,6,0));
    r[53]=worldSlot(WC_SLOTS-1u,1u)==0u && worldSlot(WC_SLOTS-2u,3u)==1u;
    old.frame=cam.screen_and_counts.w;
    old.samples=0;
    r[54]=!keepWorldRecord(cam,old,WC_MAX_AGE) && vertexSlot((WorldVertex)0)==0;
    r[55]=tailWeight(0)==1 && tailWeight(WORLD_LIGHT_TAIL)==1 &&
          tailWeight(92u)*float(WORLD_LIGHT_TAIL)==92.0;
    int3 lastCell=WORLD_GRID-1;
    r[56]=worldCellIndex(lastCell)+WORLD_LIGHT_STRIDE==influenceIndex(int3(0));
    Probe seed=(Probe)0;
    seed.normal=float4(up,2);
    seed.position=float4(p,778);
    Probe other=seed;
    other.position.x+=0.2;
    r[57]=redundantSeed(seed,other,1.0,float2(0.25,0)) &&
        !redundantSeed(seed,other,1.0,float2(1.0,0));
    other.position.w++;
    r[58]=seedSupport(seed,other,1.0)==0;
    other=seed;
    other.position.y+=1.0;
    r[59]=seedSupport(seed,other,1.0)<0.2 && !redundantSeed(seed,other,1.0,0);
    other=seed;
    other.normal.xyz=-up;
    r[60]=seedSupport(seed,other,1.0)==0 && sizeof(Probe)==48;
    r[61]=all(decodeJob(rayJob(8388607,63,4))==uint3(8388607,63,4)) &&
          all(decodeJob(rayJob(0,1,0))==uint3(0,1,0));
    r[62]=sizeof(RcCell)==32 && sizeof(RcRay)==12 && RC_BASE==256 && RC_RAYS==1024;
    bool roundtrip=true;
    for(uint i=0;i<RC_RAYS;i++)roundtrip=roundtrip && rcLayout.directionIndex(rcLayout.direction(i))==i;
    r[63]=roundtrip;
    RcRegion rc0,rc1;
    r[64]=rcRegion(cam,p,rc0) && rcRegion(next,p-float3(0.5,0,0),rc1)
        && rc0.level==rc1.level && all(rc0.cell==rc1.cell) && distance(rc0.fraction,rc1.fraction)<1e-4;
    bool ring=true;
    for(uint j=0;j<RC_LEVELS;j++) {
        int3 origin=rcOrigin(cam,j);
        int3 coord=origin+int3(RC_SIDE-1,0,RC_SIDE/2);
        uint slot=rcIndex(coord,j);
        ring=ring && all(rcCoord(cam,slot)==coord) &&
             rcIndex(coord+int3(RC_SIDE,0,0),j)==slot && slot/RC_CELLS==j;
    }
    r[65]=ring && rcRegion(cam,float3(-90.0,0,0),rc1) && !rcRegion(cam,float3(-220.0,0,0),rc1);
    r[66]=rcRank(false,3,1)<rcRank(true,0,24) && rcRank(true,0,10)<rcRank(true,0,1)
        && rcRank(true,0,20)<rcRank(true,3,20);
    float3 recon=rcLocation(cam,rc0.cell,rc0.level)+rc0.fraction*rcStep(rc0.level);
    r[67]=distance(recon,p)<0.001;
    uint corners=0;
    for(uint j=0;j<8;j++) {
        int3 q=rcCorner(j);
        corners|=1u<<uint(q.x+2*q.y+4*q.z);
    }
    r[68]=corners==255u && abs(rcMinimum(1)-3.608439)<1.e-5;
    other=seed;
    other.position.w++;
    other.position.x+=0.10;
    r[69]=probeFallback(seed.position.xyz,up,2,1,other)>0.95;
    other.position.y+=0.05;
    r[70]=probeFallback(seed.position.xyz,up,2,1,other)==0;
    other=seed;
    other.normal.xyz=normalize(float3(0.8,0.2,0));
    r[71]=probeFallback(seed.position.xyz,up,2,1,other)==0;
    // Non-divisible groups still cover every requested tile without overflow.
    uint visited=0;
    for(uint f=0;f<4;f++)for(uint j=0;j<3;j++)
        visited|=1u<<rotatingMember(j,4u,10u,f);
    r[72]=visited==1023u && rotatingMember(0,1,1,31)==0;
    b=a;
    b.position^=128u<<8;
    r[73]=worldKey(a)==worldKey(b) && worldTag(a)!=worldTag(b) && !sameSurface(a,b);
    r[74]=linearThread64(uint3(0,1,0))==65535u*64 && linearThread64(uint3(123,0,0))==123;
    r[75]=geometryIndex(lastCell)+1u==dynamicIndex(int3(0)) &&
          dynamicIndex(lastCell)+1u==uint(WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y*(WORLD_LIGHT_STRIDE+WORLD_LIGHT_REVISIONS));
    uint tag=receiverKey(cam,p,up,19);
    r[76]=tag!=0 && tag!=receiverKey(cam,p,-up,19);
    next=cam;
    next.cacheAnchor.x++;
    next.cacheFraction.x=0.25;
    r[77]=tag==receiverKey(next,p-float3(0.5,0,0),up,19);
    next.surfaceEpoch++;
    r[78]=tag!=receiverKey(next,p-float3(0.5,0,0),up,19);
    r[79]=recentGuide(uint2(tag,2),tag,2+GUIDE_TTL)
        && !recentGuide(uint2(tag,2),tag,3+GUIDE_TTL)
        && !recentGuide(uint2(tag,2),tag,2)
        && !recentGuide(uint2(tag,1),tag+1,2);
    VisibilityGuide fresh=(VisibilityGuide)0,oldGuide=(VisibilityGuide)0;
    observeLight(fresh,2,false);
    observeLight(oldGuide,2,true);
    observeLight(oldGuide,38,true);
    VisibilityGuide result=supplementGuide(fresh,oldGuide);
    r[80]=guideWeight(result,2)==guideWeight(fresh,2) && guideWeight(result,38)==1;
    r[81]=guideAddress(0xffffffffu)==GUIDE_CELLS-1
        && recentGuide(uint2(tag,0xfffffffeu),tag,1);
    r[82]=tag!=receiverKey(cam,p,up,18);
    // A key can temporarily exist in both slots if a conflicting receiver
    // used its preferred slot last frame. The newest measurement wins.
    r[83]=selectGuideSlot(10u,21u,uint4(10,18,10,20))==11u;
    r[84]=selectGuideSlot(11u,1u,uint4(11,0,11,0xfffffffeu))==10u;
    r[85]=selectGuideSlot(11u,1u,uint4(10,0,11,0xfffffffeu))==11u;
    // Higher-level providers expect current -> previous screen offsets.
    GpuCamera motionCam=(GpuCamera)0;
    float4 displaced=float4(0.25,-0.125,3,1);
    r[86]=all(previousOffset(motionCam,0,0,displaced)==float2(-0.25,0.125));
    motionCam.camera_flags=CAMERA_FLAG_RESET_HISTORY;
    r[87]=all(previousOffset(motionCam,0,0,displaced)==0);
    motionCam.camera_flags=0;
    motionCam.jitter_and_flags.xy=float2(0.125,-0.125);
    motionCam.prev_view_proj=float4x4(1,0,0,5, 0,1,0,6, 0,0,1,0, 0,0,-1,0);
    // A homogeneous sky direction ignores translation. A point includes it.
    float4 skyVector=float4(0.25,-0.25,-2,0);
    r[88]=all(previousOffset(motionCam,0,skyVector,0)==0);
    r[89]=all(previousOffset(motionCam,0,float4(skyVector.xyz,0.25),0)==float2(0.3125,0.375));
    r[90]=all(previousOffset(motionCam,0,-skyVector,0)==0);
    r[91]=reflectedDistance((249u<<16)|160u)==2.5 && reflectedDistance(0u)==65504.0;
    float3 signColor=float3(48,9,3);
    float3 flat=reflectionCone(signColor,signColor,signColor,signColor,signColor);
    r[92]=all(abs(flat-signColor)<0.0001);
    r[93]=all(reflectionCone(0,0,0,0,0)==0);
    float3 impulse=reflectionCone(0,signColor,0,0,0);
    r[94]=lightLuma(impulse)>0 && lightLuma(impulse)<lightLuma(signColor)/6.0;
    r[95]=all(abs(impulse/impulse.z-signColor/signColor.z)<0.0001);
    r[96]=all(abs(impulse-reflectionCone(0,0,0,signColor,0))<1e-6);

    // Equal-area charts need to round-trip on both hemispheres.
    bool chart=true,parents=true;
    float3 first=0,second=0;
    float projected=0;
    [loop]for(uint i=0;i<256u;i++) {
        float3 d=equalAreaCenter(i,16);
        chart=chart && equalAreaIndex(d,16)==i && abs(dot(d,d)-1)<1.e-5;
        first+=d/256;
        second+=d*d/256;
        if(i>=PROBE_RAYS)continue;
        parents=parents && equalAreaIndex(screenLayout.baseDirection(i),PROBE_TRACE_SIDE)==i;
        [unroll]for(uint k=1;k<=4;k++) {
            float3 leaf=probeRay(i,k,0.5);
            uint child=screenLayout.child(i,k-1);
            parents=parents && equalAreaIndex(leaf,PROBE_TRACE_SIDE)==i &&
                screenLayout.parent(child)==i && screenLayout.directionIndex(leaf)==child;
            projected+=max(0,dot(leaf,up))*cellArea(k);
        }
    }
    r[97]=chart && all(abs(first)<1.e-5) && all(abs(second-1.0/3)<0.01);
    r[98]=parents && abs(projected-16)<0.25;
    r[99]=equalAreaDirection(float2(0,0)).z==-1 && equalAreaDirection(0.5).z==1 &&
          all(abs(equalAreaUV(float3(0,0,1))-0.5)<1.e-6);
    r[100]=all(probeGrid(uint2(17,33))==uint2(2,3)) && all(probeGrid(uint2(1,16))==1);
    // Sweep partial blocks in both dimensions. Every pooled slot must
    // have exactly one writer, with no gaps or writes beyond the directory.
    bool contiguous=true;
    [loop]for(uint h=1;h<=19;h++) {
        [loop]for(uint w=1;w<=19;w++) {
            uint2 shape=uint2(w,h);
            uint nextSlot=w*h;
            [loop]for(uint y=0;y<h;y+=8) {
                [loop]for(uint x=0;x<w;x+=8) {
                    uint2 block=adaptiveBlock(uint2(x,y),shape);
                    contiguous=contiguous && nextSlot==block.x && block.y>0 && block.y<=32;
                    nextSlot+=block.y;
                }
            }
            contiguous=contiguous && nextSlot==probeCapacity(shape) && nextSlot==w*h+(w*h+1)/2;
        }
    }
    r[101]=contiguous && sizeof(DirectionTile)==16+12*PROBE_RAYS && sizeof(DirectionBin)==12 &&
           equalAreaNeighbor(int2(-1,2),8)==40 && equalAreaNeighbor(int2(8,2),8)==47 &&
           equalAreaNeighbor(int2(-1,-1),8)==63;
    DirectionBin testBin=encodeBin(float4(0.25,2,4,17),-1.25,2.5,5);
    r[102]=all(abs(binValue(testBin)-float4(0.25,2,4,17))<0.001) &&
        binArea(testBin)==2.5 && hitDistance(testBin)==-1.25 && unpackPair(testBin.support).y==5 &&
        probeHitAgreement(up,0,1,1)==1 && probeHitAgreement(up,0,-1,1)==0 &&
        probeHitAgreement(up,float3(1,0,0),1,1,true)==1 && probeHitAgreement(up,0,-1,1,true)==0 &&
        probeHitAgreement(float3(0,0,1),float3(1,0,0),1,40)==0 &&
        probeHitAgreement(float3(0,0,1),float3(1,0,0),40,40)>0.8;
    r[103]=cellArea(0)==1 && cellArea(1)+cellArea(2)+cellArea(3)+cellArea(4)==1;
    uint strata=0;
    for(uint j=0;j<16;j++){
        uint2 xy=uint2(shiftedRanks(uint2(234u,21u),j)*4);
        strata|=1u<<(xy.x+4u*xy.y);
    }
    r[104]=strata==65535 && all(samplePhase(271)==samplePhase(15));
    r[105]=linearGroup(uint3(7,1,0))==DISPATCH_ROW_GROUPS+7 &&
           linearThread64(uint3(12,3,0))==3*64*DISPATCH_ROW_GROUPS+12;
    r[106]=all(abs(equalAreaDirection(equalAreaUV(normalize(float3(-1,-2,-3))))-
                  normalize(float3(-1,-2,-3)))<1.e-5);

    DiffuseSH single=projectDiffuse(up,1);
    DiffuseSH pairSH=addDiffuse(single,projectDiffuse(-up,1));
    r[107]=abs(diffuseDensity(single,up)-4.25)<1.e-5 &&
           diffuseDensity(single,up)>diffuseDensity(single,-up) &&
           abs(diffuseDensity(pairSH,up)-diffuseDensity(pairSH,-up))<1.e-5;
    float3 testN=normalize(float3(2,-3,4));
    float3 testD=normalize(float3(-3,1,5));
    float dt=dot(testN,testD);
    r[108]=abs(diffuseDensity(projectDiffuse(testN,0.35),testD)-
                max(0.0,4*(0.09375+0.5*dt+0.46875*dt*dt)))<1.e-5;
    r[109]=jointDensity(1,0,1)>0 && jointDensity(1,2,1)>jointDensity(1,1,1) &&
           jointDensity(0,1,1)==0 && lightingDensity(float3(0,0,4))>lightingDensity(0) &&
           jointDensity(2,0,1)==0.1 && jointDensity(2,0,0)==2 &&
           probeDensity(1,float2(0,0),float2(8,4))==1 &&
           probeDensity(1,float2(1,0.25),float2(8,4))==1.25;
    r[110]=canDonate(-0.9,0.05) && !canDonate(-0.49,0.05) && !canDonate(-0.6,0.11);
    bool subdivisions=true;
    [loop]for(uint pidx=0;pidx<RC_BASE;pidx++) {
        [loop]for(uint child=0;child<4;child++) {
            uint fine=rcLayout.child(pidx,child);
            subdivisions=subdivisions && rcLayout.parent(fine)==pidx &&
                fine<RC_RAYS && (fine%2u)+2u*(fine/RC_RES%2u)==child;
        }
    }
    r[111]=subdivisions && sizeof(RcPage)==STRIDE_RC_PAGE;
    r[112]=!rcKeepUnused(1,2,false) && rcKeepUnused(51,51,true) && !rcKeepUnused(51,50,true)
        && rcKeepUnused(51,52-RC_KEEP,false) && !rcKeepUnused(51,51-RC_KEEP,false);
    r[113]=all(rcWrap(int3(-49,0,-1))==uint3(47,0,47)) &&
           rcIndex(int3(-49,2,0),0)==rcIndex(int3(-1,2,0),0);
    float avgFlux=0;
    [loop]for(uint k=0;k<256;k++)avgFlux+=diffuseDensity(single,equalAreaCenter(k,16))/256.0;
    r[114]=abs(avgFlux-1)<0.06;

    float3 parallax=testD*35.0;
    r[115]=rcLayout.directionIndex(parallax)==rcLayout.directionIndex(testD) &&
           all(abs(equalAreaUV(parallax)-equalAreaUV(testD))<1.e-6);

    // Use a runtime coordinate. Literal remainders may be folded by the
    // front end before the driver's SPIR-V arithmetic ever runs.
    int delta=int(thread.x);
    r[116]=all(rcWrap(int3(-24,-48,-49)+delta)==uint3(24,0,47)) &&
           all(rcWrap(int3(0x80000000u,0x7fffffffu,0x80000001u)+delta)==uint3(16,31,17));
    GpuCamera ringCam=(GpuCamera)0;
    ringCam.cacheAnchor=int3(0,85,0)+delta;
    int3 probeCell=int3(-1,326,2)+delta;
    r[117]=all(rcCoord(ringCam,rcIndex(probeCell,0))==probeCell) &&
        distance(rcLocation(ringCam,probeCell,0),float3(-0.5,326.5,2.5)*(25.0/24.0)-float3(0,340,0))<1.e-4;
    bool allLevels=true;
    [loop]for(uint level=0;level<RC_LEVELS;level++) {
        int3 anchor=rcOrigin(cam,level)+delta;
        [loop]for(int idx=0;idx<int(RC_SIDE);idx++) {
            int3 cell=anchor+int3(idx,int(RC_SIDE)-1-idx,idx);
            allLevels=allLevels && all(rcCoord(cam,rcIndex(cell,level))==cell);
        }
    }
    r[118]=allLevels;
    // Exhaust each budget's discard strata independently from the CDF phase.
    // Estimate a separate test function to catch mistaken normalization.
    bool unbiased[2]={true,true};
    [loop]for(uint budget=1;budget<=4;budget*=2) {
        [loop]for(uint trial=0;trial<2;trial++) {
            float total=0;
            [loop]for(uint batch=0;batch<16384;batch++) {
                float phase=(float(batch/budget)+0.5)*float(budget)/16384.;
                LightProposal lights=initProposal(phase,budget);
                [loop]for(uint q=0;q<8;q++)
                    offerLight(lights,q,(trial==1 && q==2)?11:1.+float(q&1u),(q%3u==0 || q==2)?0.1:1);
                SelectedLights chosen=finishLights(lights,float(batch%budget)/float(budget));
                [unroll]for(uint slot=0;slot<4;slot++) {
                    unbiased[trial]=unbiased[trial] && (slot<budget ?
                        chosen.weight[slot]>0 : chosen.weight[slot]==0 && chosen.id[slot]==0);
                    total+=chosen.weight[slot]*(chosen.id[slot]+1);
                }
            }
            unbiased[trial]=unbiased[trial] && abs(total/16384.-36.)<.2;
        }
    }
    r[119]=unbiased[0];
    r[120]=unbiased[1];
    r[121]=sizeof(SelectedLights)==32 && all(finishLights(initProposal(.5),.7).weight==0);
    DirectSignal blocked=encodeDirect(0,0,1);
    DirectSignal extreme=encodeDirect(float3(1,5,0),float3(0,0,255),0);
    r[122]=sizeof(DirectSignal)==12 && blocked.quality!=0 && blocked.diffuse==0 && blocked.specular==0;
    r[123]=maxDirectFrames(blocked)==2 && maxDirectFrames(extreme)==12;
    r[124]=all(unpackRadiance(extreme.diffuse)==float3(1,5,0)) && unpackRadiance(extreme.specular).z==255;
    r[125]=all(abs(directColor(directChroma(hdr))-hdr)<1e-4);
    uint2 keys=receiverBits(0x10203040u)|receiverBits(0xffeeddccu);
    r[126]=sizeof(VisibilityTile)==40 && acceptsReceiver(keys,0x10203040u) &&
        acceptsReceiver(keys,0xffeeddccu) && !acceptsReceiver(keys,0xffedddccu);
    LightCell input=(LightCell)0;
    input.p=float3(-3,0.5,3);
    input.normal=0xfedcba98;
    input.receiver=0x3456789a;
    input.flags=4|CELL_NOISY|CELL_DENSE|CELL_REPAIR;
    input.anchor=4;
    input.lights.id=uint4(0,LG_MAX_LIGHTS-1,41,999);
    input.lights.weight=float4(-1,1,2.5,200000.);
    LightPacket packet=encodePacket(input,641u*359u-1u);
    LightCell decoded=decodePacket(packet);
    r[127]=sizeof(LightPacket)==48 && packet.pixel==641u*359u-1u &&
        all(decoded.p==input.p) && decoded.receiver==input.receiver && decoded.normal==input.normal;
    r[128]=all(decoded.lights.id==input.lights.id) && decoded.flags==input.flags && decoded.anchor==4;
    r[129]=all(decoded.lights.weight==input.lights.weight);
    DirectSignal covered=encodeVisibility(0,0,float2(2.5,512));
    DirectSignal black=encodeVisibility(0,0,0);
    r[130]=visibilityOnly(covered) && !visibilityOnly(extreme) && !visibilityOnly(blocked);
    r[131]=all(visibilityBounds(covered)==float2(2.5,512)) && covered.diffuse==0 &&
        covered.specular==0;
    r[132]=black.quality!=0 && all(visibilityBounds(black)==0);
    r[133]=all(visibilityBounds(encodeVisibility(0,0,float2(-1,1e8)))==float2(0,65504));
    // A coarse face match still needs the normal and plane test.
    float3 slant=normalize(float3(1,2,0));
    SurfaceRecord tilted=makeSurface(cam,p,slant,37,0.6,0);
    r[134]=cacheFace(up)==cacheFace(slant) && worldKey(a)==worldKey(tilted) &&
           worldTag(a)!=worldTag(tilted) && !sameSurface(a,tilted);
    // Translate along a tilted surface. The depth layer follows the plane.
    SurfaceRecord tangent=tilted;
    tilted.position=(tilted.position&0xff000000u)|0x803080u;
    tangent.position=(tangent.position&0xff000000u)|0x8020a0u;
    r[135]=worldTag(tilted)==worldTag(tangent) && sameSurface(tilted,tangent);
    r[136]=worldRetention(64,WC_CAPACITY/4u,1000)==63u &&
           worldRetention(42,WC_CAPACITY/3u,1000)==42u;
    r[137]=worldRetention(12,WC_CAPACITY,1000)==13u &&
           worldRetention(WC_MAX_AGE,WC_CAPACITY,1000)==WC_MAX_AGE;
    r[138]=worldRetention(33,0,1000)==31u && worldRetention(4,0,1000)==4u;
    r[139]=worldKey(left)==0x60030201u && worldStart(worldKey(left))==537902u;
    r[140]=cacheLevel(float3(5.11,0,0))==0 && cacheLevel(float3(-5.13,0,0))==1 &&
           cacheLevel(float3(10.25,0,0))==2;
    GpuCamera negative=(GpuCamera)0;
    negative.cacheAnchor=int3(-1,-4,-3);
    SurfaceRecord across=makeSurface(negative,float3(-0.09,0.1,0),up,1,0,0);
    r[141]=all(across.cell==int3(-32,-125,-94)) && inWorldRange(negative,across);
    across.cell.x+=256;
    r[142]=!inWorldRange(negative,across);
    r[143]=worldFrameWeight(0)==1 && worldFrameWeight(1)==0.5 &&
           worldFrameWeight(500)==1.0/16.0;
    r[144]=all(clampWorldRay(float3(80,-1,20))==float3(40,0,10)) &&
           all(quantizeWorldLight(80.0)*WC_MAX_SAMPLES==4000000000u);
    float3 slide=worldTangentOffset(slant,float2(0.08,0.83));
    r[145]=abs(dot(slant,slide))<1.e-5 && length(slide)<0.708;
    float3 glossy=sampleGgxReflection(up,up,0,0,0.3,float2(0,0));
    r[146]=all(isfinite(glossy)) && dot(glossy,up)>0.999;
    SurfaceRecord inherited=worldParent(a);
    r[147]=all(inherited.cell==parent.cell) && distance(recordPosition(cam,inherited),p)<0.002;
    SurfaceRecord negParent=worldParent(across);
    r[148]=all(negParent.cell==int3(112,-63,-47)) && surfaceLevel(negParent)==1;
    float jac;
    float3 rad=rcParallax(float3(1,0,0),float3(1,0,0),3.0,jac);
    r[149]=abs(jac-4.0/9.0)<1.e-5 && length(rad-float3(3,0,0))<1.e-5;
    rad=rcParallax(float3(0,1,0),float3(1,0,0),3.0,jac);
    r[150]=abs(length(rad)-3.0)<1.e-5 && abs(jac-sqrt(8.0)/3.0)<1.e-5;
    r[151]=rcTraceCost(float3(0,1,0))==4 && rcTraceCost(float3(40,0,0))==1 &&
        rcNearEnd(0)==rcMinimum(1) && RC_TILE_COUNT==4;
    SampleBudget limited={3,5};
    r[152]=limited.admitsCost(3,1,4) && !limited.admitsCost(3,2,4) &&
        limited.admitsCost(2,10,4) && !limited.admitsCost(4,0,1);
    bool layoutOk=true;
    [loop]for(uint ray=0;ray<RC_RAYS;ray++) {
        uint tile=rcParentTile(ray);
        layoutOk=layoutOk && tile<RC_TILE_COUNT &&
            dot(rcDirection(1u<<tile,ray),rcLayout.direction(ray))>0.99999 &&
            dot(rcDirection(0,ray),rcLayout.baseDirection(rcLayout.parent(ray)))>0.99999;
    }
    r[153]=layoutOk;
    // Field-space occlusion, validity, normalization and seam contracts.
    float2 opaque=float2(0.5,0.25);
    r[154]=fieldVisibility(opaque,0.5)==1 && fieldVisibility(opaque,0.6)==0.05;
    r[155]=abs(fieldVisibility(float2(0.5,0.5),1)-0.125)<1.e-5;
    r[156]=fieldWeight(1,1,1)>fieldWeight(0,1,1) &&
        fieldWeight(0,1,1)>fieldWeight(-1,1,1) && fieldWeight(1,0.05,1)<0.01;
    r[157]=fieldValid(25,256,0.02) && !fieldValid(26,256,1.0) && !fieldValid(0,256,0.01);
    r[158]=fieldKernel(0)==1 && fieldKernel(1)>fieldKernel(2) && fieldKernel(2)>0;
    ProbeClipmap field={FIELD_SIDE,FIELD_LEVELS,16};
    RcRegion field0,field1;
    r[159]=probeRegion(field,cam,p,0.5,field0) && probeRegion(field,next,p-float3(0.5,0,0),0.5,field1)
        && all(field0.cell==field1.cell) && distance(field0.fraction,field1.fraction)<1.e-4
        && field.step(0)==1.5625 && field.step(5)==50.0;
    bool fieldSeams=true;
    [loop]for(int x=-1;x<=int(FIELD_IRR_RES);x++)
        fieldSeams=fieldSeams && equalAreaNeighbor(int2(x,-1),FIELD_IRR_RES)<FIELD_IRR_RES*FIELD_IRR_RES &&
            equalAreaNeighbor(int2(x,FIELD_IRR_RES),FIELD_IRR_RES)<FIELD_IRR_RES*FIELD_IRR_RES;
    r[160]=fieldSeams;
    r[161]=rcCanUpgrade(RC_COST_BUDGET-3,0) && !rcCanUpgrade(RC_COST_BUDGET-2,0)
        && !rcCanUpgrade(1,RC_COST_BUDGET-3) && RC_MAX_UPDATES>=RC_COST_BUDGET;
    r[162]=rcColdBucket(4096)<rcColdBucket(7) && rcColdBucket(7)<rcColdBucket(1)
        && rcColdBucket(0xffffffffu)==0 && rcColdBucket(0)==15;
    uint3 address=worldDimension(uint2(4,9)+thread.xy,5,0,WORLD_SEED_LOBE);
    r[163]=all(uint3(pcg16(address)*65536.0)==uint3(41779,40731,36354));
    r[164]=all(uint3(pcg32(address)*16777216.0)==uint3(12414236,9212503,2193228));
    r[165]=all(worldVertexCoord(uint2(17,11),14)==uint2(1,5)) &&
        all(concentricDisk(float2(0.5))==0) && dot(cosineConcentric(up,float2(0.5)),up)>0.9999;
    float meanCosine=0;
    [loop]for(uint i=0;i<256;i++)meanCosine+=dot(up,cosineConcentric(up,(float2(i%16,i/16)+0.5)/16.0))/256.0;
    r[166]=abs(meanCosine-2.0/3.0)<0.015;
    r[167]=fieldDistance(fieldDistanceCode(200.0)|0xc000u)==200.0 &&
        fieldDistance(fieldDistanceCode(32.0))==32 && fieldDistance(fieldDistanceCode(0.01))<0.012;
    uint3 counts=0;
    [loop]for(uint i=0;i<256;i++) {
        Reservoir<uint> stream=(Reservoir<uint>)0;
        float u=(float(i)+0.5)/256.0;
        stream.includeRemapped(0u,1,1,u);
        stream.includeRemapped(1u,1,1,u);
        stream.includeRemapped(2u,2,1,u);
        counts[stream.selected]++;
    }
    r[168]=all(counts==uint3(64,64,128));
    samplingContracts(r+169);
}
