import core.common;
#include "core/camera_response.slang"
#include "core/surface.slang"
#include "core/bsdf.slang"
#include "core/dielectric.slang"
#include "core/weather.slang"
#include "sampling/sequence.slang"
#include "sampling/emitter.slang"
#include "tests/emitter_contracts.slang"
#include "lighting/gi/gi_control.slang"
#include "raytracing/ray_motion.slang"
#include "raytracing/screen_depth_trace.slang"
#include "tests/depth_contracts.slang"
#include "tests/gather_contracts.slang"
#include "sampling/microfacet.slang"
#include "sampling/ray_origin.slang"
#include "lighting/world_cache/world_cache.slang"
#include "lighting/world_cache/world_cache_write.slang"
#include "lighting/world_cache/world_path.slang"
#include "sampling/reservoir.slang"
#include "lighting/direct/light_proposal.slang"
#include "lighting/direct/light_screen_guide.slang"
#include "lighting/direct/light_packet.slang"
#include "lighting/direct/tube_light.slang"
#include "lighting/direct/direct_signal.slang"

#include "lighting/radiance/probe_support.slang"
#include "sampling/validation.slang"
#include "sampling/irradiance.slang"
#include "lighting/radiance/probe_directions.slang"
#include "lighting/radiance/screen_irradiance.slang"
#include "sampling/distribution.slang"
#include "sampling/budget.slang"
#include "lighting/radiance/radiance_cache.slang"
#include "lighting/direct/direct_history.slang"
#include "post/reconstruction_guides.slang"
#include "effects/reflection_filter.slang"
#include "tests/sampling_contracts.slang"

bool reflectionBudgetContract() {
    // GGX widths 0.0324 and 0.1444 delimit the fade. Their midpoint should
    // divide sky and traced energy equally, even though perceptual r is curved.
    float previous = 1.0;
    [loop] for (uint i = 0; i < 256; ++i) {
        float r = float(i) / 255.0;
        float weight = traceWeight(r);
        if (!(weight >= 0.0 && weight <= previous)) return false;
        if (r <= 0.18 && weight != 1.0) return false;
        if (r >= 0.38 && weight != 0.0) return false;
        previous = weight;
    }
    return abs(traceWeight(sqrt(0.0884)) - 0.5) < 1.e-5;
}

void displayContracts(uint* r) {
    DisplayHistory old = (DisplayHistory)0;
    bool exact = true;
    [loop] for (uint i = 0; i < 32u * 4u * 64u; ++i) {
        old.surface = 1u + i / 256u;
        old.state = (i / 64u) % 4u;
        old.contrast = float(i & 63u) / 63.0;
        float a = packDisplayHistory(false, old);
        DisplayHistory read = unpackDisplayHistory(a);
        exact = exact && (asuint(a) & 8191u) == 0u && a >= 1 && a < 256 && read.surface == old.surface &&
                read.state == old.state && abs(read.contrast - old.contrast) < 0.00001;
    }
    r[0] = exact;
    r[1] = displaySurface(0) == 0 && displaySurface(2048) == 32 &&
           packDisplayHistory(true, old) < 0.5 && unpackDisplayHistory(0.5).surface == 0;
    old.surface = displaySurface(73);
    old.state = 0;
    DisplayHistory next = old;
    r[2] = deferDisplayClamp(old, next, float3(0,0.3,0.1), 0, true, 0) == 1 && next.state == 1;
    old = unpackDisplayHistory(packDisplayHistory(false, next));
    r[3] = deferDisplayClamp(old, next, 0.2, 0, true, 0) == 0;
    r[4] = deferDisplayClamp(old, next, -0.2, 0, true, 0) == 1 && next.state == 2;
    r[5] = deferDisplayClamp(old, next, -0.2, 1, true, 0) == 0;
    r[6] = deferDisplayClamp(old, next, -0.2, 0, false, 0) == 0;
    r[7] = deferDisplayClamp(old, next, -0.2, 0, true, 1) == 0;
    next.surface = displaySurface(74);
    bool changed = deferDisplayClamp(old, next, -0.2, 0, true, 0) == 0;
    bool first = displayCoverage(old, next, 0, true) == 0;
    DisplayHistory switched = unpackDisplayHistory(packDisplayHistory(false, next));
    DisplayHistory back = old;
    bool across = displayCoverage(switched, back, 0, true) == 1;
    bool moving = displayCoverage(switched, back, 1, true) == 0;
    bool noJitter = displayCoverage(switched, back, 0, false) == 0;
    back.surface = 0;
    r[8] = changed && first && across && moving && noJitter &&
        displayCoverage(switched, back, 0, true) == 0;
}

// Both colors remain in the spatial box while a sprite moves across sky.
// Reprojection should reject the old color, but preserve a thin silhouette.
bool skySpriteContract() {
    DisplayFootprint f = (DisplayFootprint)0;
    float3 sky = float3(0.68, 0.76, 0.91);
    float3 leaf = float3(0.82, 0.48, 0.14);
    f.low = min(sky, leaf);
    f.high = max(sky, leaf);
    f.current = leaf;
    bool entering = resolveChange(0, sky, f, 0) == 1;
    f.current = sky;
    bool leaving = resolveChange(0, leaf, f, 0) == 1 && resolveChange(0, sky, f, 0) == 0;
    f.maxAlpha = SKY_LIGHT_ALPHA;
    bool star = !openSky(f) && resolveChange(0, leaf, f, 0) == 0;
    f.maxAlpha = 1;
    return entering && leaving && star && resolveChange(0, leaf, f, 0) == 0;
}

void mipContracts(uint* r) {
    GpuVtDescriptor d=(GpuVtDescriptor)0;
    d.cutoff=128;
    d.width=1024;
    d.height=512;
    d.response0.x=(71u*128u)<<16;
    d.response1.w=65535u;
    r[0]=sizeof(GpuVtDescriptor)==64 && vtResponse(d,14u)==65535 && vtResponse(d,1u)==9088;
    uint count=0;
    [loop]for(uint i=0;i<4096u;i++){
        float2 uv=(float2(i%64,i/64)+0.5)/64;
        count+=uint(vtCalibratedAlpha(d,1u,uv,64.0/255.0)>=0.5);
    }
    r[1]=count>=960u && count<=1088u;
    r[2]=vtCalibratedAlpha(d,0u,0,0.2)==0.2 && vtRank(float2(0.3,0.5))==vtRank(float2(-0.7,1.5));
    d.cutoff=255;
    r[3]=vtCalibratedAlpha(d,1u,0,0.9)==1.0 && vtCalibratedAlpha(d,1u,0,0.1)<1.0;
    d.flags=VT_FLAG_NORMAL_MAP;
    d.response0.x=16384u<<16;
    float4 normal=vtFilterMip(d,1u,0,float4(0.5,0.5,1,1));
    r[4]=abs(normal.a-0.25)<0.00001 && all(normal.rgb==float3(0.5,0.5,1));
    r[5]=vtLod(d,float2(0.25,0),float2(0,1.0/512))==5;
}

void coverageContracts(uint* r) {
    GpuMaterial m=(GpuMaterial)0;
    m.extra_slots.w=MAT_FLAG_COVERAGE_PAIR;
    m.custom_vec0=float4(4,1,0,1);
    m.custom_vec1=float4(0,48,0,0);
    m.parameter=float4(0,16u<<12,63u<<18,32u<<12);
    SurfaceData a=(SurfaceData)0;
    a.base=float3(1,0,0);
    SurfaceData b=(SurfaceData)0;
    b.shading=SHADING_EMITTER;
    b.emission=m.custom_vec0.rgb;
    float3x3 scale=float3x3(2,0,0,0,2,0,0,0,2);
    float3 eye=float3(0,0,1);
    float le=filterCoverage(m,scale,eye,0.09,a);
    r[0]=le==0 && all(a.base==float3(1,0,0)) && all(a.emission==0);
    float last=0;
    bool smooth=true;
    [loop] for(uint i=0;i<=64;i++) {
        SurfaceData test=a;
        float e=filterCoverage(m,scale,eye,float(i)/128,test);
        smooth=smooth && e>=last && e-last<0.02;
        last=e;
    }
    r[1]=smooth;
    float x=filterCoverage(m,scale,eye,0.5,a);
    float y=filterCoverage(m,scale,eye,0.5,b);
    r[2]=abs(x-16.0/63)<1e-5 && x==y && all(a.emission==b.emission) &&
         all(a.base==b.base) && a.rough==b.rough && a.metal==b.metal && a.shading==b.shading;
    r[3]=abs(a.base.x+0.25*a.emission.x-1)<1e-5;
    uint key=7u|(uint(round(y*65535.0))<<10);
    r[4]=all(abs(coverageEmission(m,key)-a.emission)<=m.custom_vec0.rgb*(0.501/65535.0));
    float rev=filterCoverage(m,scale,-eye,1.0,a);
    r[5]=abs(rev-48.0/63)<1e-5;
    float e0=directionalCoverage(m,float3(1.00001,0,1));
    float e1=directionalCoverage(m,float3(1,0,1.00001));
    r[6]=abs(e0-e1)<1e-5 && abs(directionalCoverage(m,float3(0.5,0,1))-8.0/63)<1e-5;
}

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
    r[15]=sizeof(WorldVertex)==48 && sizeof(WorldSum)==STRIDE_WC_SUM && sizeof(GpuMaterial)==240 && sizeof(GpuVoxelCell)==24;
    float3 scene=float3(0.15,3.0,16.0);
    float3 hdrAtZero=finiteScene(scene)*displayExposureScale(0.0);
    r[16]=all(hdrAtZero==scene) && all(abs(finiteScene(scene)*displayExposureScale(-1.0)*2.0-hdrAtZero)<0.00001)
        && displayExposureScale(-40.0)==displayExposureScale(-32.0)
        && displayExposureScale(40.0)==displayExposureScale(32.0);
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
    r[27]=sizeof(GpuAtmosphereParams)==96 && sizeof(GpuCamera)==864;
    r[28]=all(cloudInterval(30,0.5,500,float2(100,50))==float2(140,240));
    r[29]=all(cloudInterval(220,-1,500,float2(100,50))==float2(70,120))
        && all(cloudInterval(125,1,10,float2(100,50))==float2(0,10));
    r[30]=all(cloudInterval(100,0,20,float2(100,50))==float2(0,20))
        && all(cloudInterval(95,0,20,float2(100,50))==0);
    r[31]=all(skyCoords(float3(1,0,0))>=0) && all(skyCoords(float3(0,1,0))<=1);
    r[32]=abs(skyCoords(float3(0,1,0)).y-0.995)<0.0001;
    r[33]=abs(skyCoords(float3(0,-1,0)).y-0.005)<0.0001;
    r[34]=diskResponse(0,0.01,0.001)>0;
    r[35]=diskResponse(0.5,0.01,0.001)==0;
    r[36]=abs(diskResponse(0,0.01,0.0001)/diskResponse(0,0.02,0.0001)-4)<0.002;
    DisplayFootprint area=(DisplayFootprint)0;
    area.maxAlpha=2;
    area.changeSum=1;
    bool isolated=resolveChange(2,1,area, 0)==0;
    area.changeSum=9;
    r[37]=isolated && resolveChange(1,1,area, 0)==0;
    area.high=0.6;
    r[38]=resolveChange(2,float3(0.5,0.2,0.1),area, 0)==0;
    area.high=0.2;
    r[39]=resolveChange(2,float3(0.5,0.2,0.1),area, 0)==1 &&
        resolveChange(2,float3(0.5,0.2,0.1),area, 1)==0;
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
    r[42]=wasVisible(seen,0) && !wasHidden(seen,0);
    r[43]=!wasVisible(blind,0) && wasHidden(blind,0);
    const MegaLightsQuality reference={0.001,float2(.1,.4),float2(20,5),float2(2,1),4};
    r[44]=abs(reference.mass(1,false,true)/reference.mass(1,true,true)-.1)<1e-6 &&
        abs(reference.mass(1,false,false)/reference.mass(1,true,true)-.4)<1e-6 &&
        MEGA_QUALITY.mass(1,false,true)<MEGA_QUALITY.mass(1,false,false) &&
        MEGA_QUALITY.mass(1,false,false)<MEGA_QUALITY.mass(1,true,false);
    observeLight(blind,0,true);
    r[45]=wasVisible(blind,0) && wasHidden(blind,0) && sizeof(VisibilityGuide)==24;
    // Each draw carries reciprocal probability *before* the budget division.
    StratifiedCdf4 picked=stratifiedCdf4(0.5);
    appendMass(picked,3,1);
    appendMass(picked,9,3);
    SelectedLights sel=finishLights(picked,4);
    r[46]=all(sel.sample==uint4(3,9,9,9)) && sel.weight.x==4 && all(abs(sel.weight.yzw-4./3.)<1e-5);
    r[47]=canMerge(3,3) && !canMerge(3,4) && !canMerge(3|LIGHT_INDEPENDENT,3);
    r[48]=reference.shadingWeight(800,true)==20 && reference.shadingWeight(800,false)==5 &&
        MEGA_QUALITY.shadingWeight(1.e5,true)==4*MEGA_QUALITY.shadingWeight(1.e5,false) &&
        MEGA_QUALITY.shadingWeight(96,false)==96 && MEGA_QUALITY.shadingWeight(2,false)==2;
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
    seed.depth=2;
    seed.normal=up;
    seed.position=p;
    seed.pixel=21*100+5;
    Probe other=seed;
    other.position.x+=0.2;
    r[57]=adaptiveTent(float2(1,21),other,100)==0.75 &&
        adaptiveTent(float2(21,21),other,100)==0;
    r[58]=all(planeWeights(p,up,2,false,other)==1);
    other.position.y+=1.;
    r[59]=all(planeWeights(p,up,2,false,other)<MIN_PROBE_WEIGHT);
    other.depth=0;
    r[60]=all(planeWeights(p,up,2,false,other)==0) && sizeof(Probe)==48;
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
    other.position.y+=0.06;
    float2 depthMetric=planeWeights(p,up,2,false,other);
    float2 leaves=planeWeights(p,up,2,true,other);
    r[69]=depthMetric.x<MIN_PROBE_WEIGHT && depthMetric.y>0.5;
    r[70]=leaves.x>MIN_PROBE_WEIGHT && leaves.y==depthMetric.y;
    r[71]=chooseProbe(float4(0,1,0,0),0)==1 && chooseProbe(float4(1,0,1,0),.5)==2 &&
        chooseProbe(float4(1,0,0,2),1)==3 && chooseProbe(float4(0,.01,0,0),.92)==1;
    // A partial last column keeps both rows in the rotation and never
    // wraps a representative to the next scanline.
    uint visited=0;
    for(uint f=0;f<4;f++) {
        uint2 edge=lightRepresentative(uint2(320,1),uint2(641,359),f);
        visited|=edge.x==640?1u<<edge.y:1u;
    }
    r[72]=visited==12;
    b=a;
    b.position^=128u<<8;
    r[73]=worldKey(a)==worldKey(b) && worldTag(a)!=worldTag(b) && !sameSurface(a,b);
    r[74]=linearThread64(uint3(0,1,0))==65535u*64 && linearThread64(uint3(123,0,0))==123;
    r[75]=geometryIndex(lastCell)+1u==dynamicIndex(int3(0)) &&
          dynamicIndex(lastCell)+1u==uint(WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y*(WORLD_LIGHT_STRIDE+WORLD_LIGHT_REVISIONS));
    uint pattern=0;
    [unroll]for(uint f=0;f<4;f++) {
        uint2 q=lightRepresentative(uint2(0),uint2(641,359),f);
        pattern|=1u<<(q.x+2*q.y);
    }
    r[76]=pattern==15 && all(lightRepresentative(uint2(320,179),uint2(641,359),3)==uint2(640,358));
    r[77]=guideTile(uint2(641,359),uint2(640,358))==81*45-1;
    r[78]=all(visibleBits(scalarHash32(1234))<128) && all(hiddenBits(scalarHash32(1234))<64);
    float4 weights=float4(.125,.375,.5,0);
    r[79]=selectBilinear(weights,.1)==0 && selectBilinear(weights,.3)==1 && selectBilinear(weights,.8)==2;
    r[80]=upsampleWeight(float2(0),0,1)==4 && upsampleWeight(float2(0),.2,1)<1.e-6;
    r[81]=abs(upsampleWeight(float2(1),0,1)-1)<1.e-6 &&
        abs(upsampleWeight(float2(1),0,0)-.01)<.001;
    uint2 accepted=uint2(packGuide(10.,7.,1),historyNormal(up,58));
    float4 projectedDirect=float4(0,0,10,7);
    r[82]=directTap(accepted,projectedDirect,1,58) && !directTap(accepted,projectedDirect,1,59);
    r[83]=!directTap(accepted,float4(0,0,10,8),1,58) && !directTap(uint2(0),projectedDirect,1,58);
    r[84]=!directTap(accepted,float4(0,0,11,7),1,58) && directTap(accepted,float4(0,0,11,7),.1,58);
    r[85]=MEGA_QUALITY.falloff(MEGA_QUALITY.minSampleWeight)==0 && abs(MEGA_QUALITY.falloff(2*MEGA_QUALITY.minSampleWeight)-.87890625)<1.e-5;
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
    // Thin and partial views must never index an absent probe or
    // create negative weights beyond the last column.
    bool contiguous=true;
    uint xRanks=0,yRanks=0;
    [loop]for(uint f=0;f<8;f++) {
        uint2 jitter=probeJitter(f);
        xRanks|=1u<<(jitter.x/2);
        yRanks|=1u<<(jitter.y/2);
        [loop]for(uint h=1;h<=19;h++) {
            uint2 size=uint2(2*h+1,h);
            uint2 shape=probeGrid(size);
            ProbeFootprint q=probeFootprint(float2(size-1),shape,f);
            float sum=0;
            [unroll]for(uint j=0;j<4;j++) {
                contiguous=contiguous && q.tile(j,shape)<uniformCount(shape) && q.weight(j)>=0;
                sum+=q.weight(j);
            }
            uint n=uniformCount(shape);
            contiguous=contiguous && abs(sum-1.)<1.e-5 && probeCapacity(shape)==n+n/2;
        }
    }
    contiguous=contiguous && xRanks==255 && yRanks==255 && all(probeJitter(5)==uint2(10,14));
    r[101]=contiguous && sizeof(DirectionTile)==16+8*PROBE_RAYS && sizeof(DirectionBin)==8 &&
           equalAreaNeighbor(int2(-1,2),8)==40 && equalAreaNeighbor(int2(8,2),8)==47 &&
           equalAreaNeighbor(int2(-1,-1),8)==63;
    DirectionBin testBin=encodeBin(float3(0.25,2,4),1.25,0.75,0.25);
    r[102]=all(abs(binValue(testBin)-float3(0.25,2,4))<0.001) &&
        binArea(testBin)==0.75 && hitDistance(testBin)==1.25 && movingArea(testBin)==0.25 &&
        probeHitAgreement(up,0,1,1)==1 && probeHitAgreement(up,0,-1,1)==1 && probeHitAgreement(up,0,1,-1)==0 &&
        probeHitAgreement(up,float3(1,0,0),1,1,true)==1 && probeHitAgreement(up,0,1,-1,true)==0 &&
        probeHitAgreement(float3(0,0,1),float3(1,0,0),1,40)==0 &&
        probeHitAgreement(float3(0,0,1),float3(1,0,0),40,40)>0.8;
    r[103]=cellArea(0)==1 && cellArea(1)+cellArea(2)+cellArea(3)+cellArea(4)==1;
    uint2 slices=0;
    for(uint j=0;j<64;j++) {
        uint2 xy=noiseTile(uint2(7,11),j)/NOISE_TILE_SIDE;
        uint slice=xy.x+NOISE_FRAMES_PER_ROW*xy.y;
        slices[slice>>5]|=1u<<(slice&31u);
    }
    r[104]=all(slices==0xffffffffu) && all(noiseTile(uint2(7,11),64)==uint2(7,11));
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
           jointDensity(1,2,2)==1 &&
           jointDensity(1,2.5,2)==1.25;
    r[110]=canDonate(0.05) && !canDonate(0.10) && !canDonate(0.11);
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
    r[113]=all(rcVolume.wrap(int3(-49,0,-1))==uint3(47,0,47)) &&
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
    r[116]=all(rcVolume.wrap(int3(-24,-48,-49)+delta)==uint3(24,0,47)) &&
           all(rcVolume.wrap(int3(0x80000000u,0x7fffffffu,0x80000001u)+delta)==uint3(16,31,17));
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
    // Integrate the uncapped estimator over a complete stratified sequence.
    // Estimate a separate test function to catch mistaken normalization.
    bool unbiased[2]={true,true};
    [loop]for(uint budget=1;budget<=4;budget*=2) {
        [loop]for(uint trial=0;trial<2;trial++) {
            float total=0;
            [loop]for(uint batch=0;batch<16384;batch++) {
                float phase=(float(batch)+0.5)/16384.;
                StratifiedCdf4 lights=stratifiedCdf4(phase,budget);
                [loop]for(uint q=0;q<8;q++)
                    appendMass(lights,q,((trial==1 && q==2)?11:1.+float(q&1u))*((q%3u==0 || q==2)?0.1:1));
                SelectedLights chosen=finishLights(lights,budget);
                [unroll]for(uint slot=0;slot<4;slot++) {
                    unbiased[trial]=unbiased[trial] && (slot<budget ?
                        chosen.weight[slot]>0 : chosen.weight[slot]==0 && chosen.sample[slot]==0);
                    total+=chosen.weight[slot]*(chosen.sample[slot]+1)/float(budget);
                }
            }
            unbiased[trial]=unbiased[trial] && abs(total/16384.-36.)<.2;
        }
    }
    r[119]=unbiased[0];
    r[120]=unbiased[1];
    r[121]=sizeof(SelectedLights)==32 && all(finishLights(stratifiedCdf4(.5),4).weight==0);
    DirectSignal blocked=encodeDirect(0,0,1);
    DirectSignal extreme=encodeDirect(float3(1,5,0),float3(0,0,255),0);
    r[122]=sizeof(DirectSignal)==12 && blocked.quality!=0 && blocked.diffuse==0 && blocked.specular==0;
    r[123]=maxDirectFrames(directConfidence(blocked))==2 && maxDirectFrames(directConfidence(extreme))==12;
    r[124]=all(unpackRadiance(extreme.diffuse)==float3(1,5,0)) && unpackRadiance(extreme.specular).z==255;
    r[125]=all(abs(directColor(directChroma(hdr))-hdr)<1e-4);
    r[126]=sizeof(DirectRecord)==32 && directConfidence(extreme)==0 && directConfidence(blocked)==1;
    SelectedLights sourcePacket;
    sourcePacket.sample=uint4(0,4095|LIGHT_SUPPRESSED,41,999|LIGHT_INDEPENDENT);
    sourcePacket.weight=float4(-1,0,2.5,200000.);
    LightPacket packet=encodePacket(p,up,sourcePacket);
    SelectedLights decoded=decodePacket(packet);
    r[127]=sizeof(LightPacket)==40 && all(packet.p==p) && dot(up,unpackDirection16(packet.normal))>.99999;
    r[128]=all(decoded.sample==sourcePacket.sample);
    r[129]=all(decoded.weight==sourcePacket.weight);
    DirectSignal hole=(DirectSignal)0;
    hole.quality=DIRECT_HOLE;
    r[130]=!supportedDirect(hole) && supportedDirect(extreme) && supportedDirect(blocked);
    r[131]=all(directFactors(0,0,0).diffuse==float3(.04));
    r[132]=all(directFactors(1,0,1).specular==float3(1));
    r[133]=all(directFactors(1,1,0).diffuse==float3(.04));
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
    float3 rad=rcParallax(float3(1,0,0),float3(1,0,0),3.0);
    r[149]=length(rad-float3(3,0,0))<1.e-5;
    rad=rcParallax(float3(0,1,0),float3(1,0,0),3.0);
    r[150]=abs(length(rad)-3.0)<1.e-5 && abs(rad.x-sqrt(8.0))<1.e-5 && abs(rad.y-1.0)<1.e-5;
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
    r[154]=fieldVisibility(opaque,0.5)==1 && fieldVisibility(opaque,0.6)==0.0 && fieldVisibility(float2(0.5,0.24),0.6)==0.0;
    r[155]=abs(fieldVisibility(float2(0.5,0.5),1)-0.125)<1.e-5;
    r[156]=fieldWeight(1,1,1)>fieldWeight(0,1,1) &&
        fieldWeight(0,1,1)>fieldWeight(-1,1,1) && fieldWeight(1,0.0,1)<=0.0002;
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
    uint3 address=uint3(uint2(4,9)+thread.xy,75);
    r[163]=all(uint3(pcg16(address)*65536.0)==uint3(41779,40731,36354))
        && all(worldDimension(uint2(4,9)+thread.xy,5,1,WORLD_DIRECTION)==uint3(uint2(4,9)+thread.xy,5u*(5u*WC_BOUNCES+1u)+WORLD_DIRECTION));
    r[164]=all(uint3(pcg32(address)*16777216.0)==uint3(12414236,9212503,2193228));
    r[165]=all(worldVertexCoord(uint2(17,11),4u*WC_BOUNCES+1u)==uint2(1,3)) &&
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
    emitterContracts(r+201);
    gatherContracts(r+211);
    irradianceContracts(r+226);
    motionContracts(r+238,pc.output+2048);
    depthContracts(r+244,pc.output+2304);
    coverageContracts(r+256);
    mipContracts(r+263);
    displayContracts(r+269);
    pageScoreContracts(r+278);
    r[281]=reflectionBudgetContract();
    r[282]=skySpriteContract();
    {
        // Tube per-sample integration & packet receiver metadata contracts.
        LightPacket metaPkt = encodePacket(p, up, sourcePacket, encodePacketMeta(0.25, true));
        SelectedLights metaDec = decodePacket(metaPkt);
        float mr0; bool mc0;
        decodePacketMeta(metaPkt.ids, mr0, mc0);
        LightPacket metaPkt1 = encodePacket(p, up, sourcePacket, encodePacketMeta(0.85, false));
        float mr1; bool mc1;
        decodePacketMeta(metaPkt1.ids, mr1, mc1);
        r[283] = sizeof(LightPacket) == 40 && all(metaDec.sample == sourcePacket.sample)
            && abs(mr0 - 0.25) < 0.01 && mc0 && abs(mr1 - 0.85) < 0.01 && !mc1;

        GpuLight tube = (GpuLight)0;
        tube.pos_and_range = float4(0.0, 3.3, 0.0, 14.0);
        tube.dir_and_type = float4(1.0, 0.0, 0.0, 5.0);
        tube.shape_params = float4(0.26, 9.1, 0.0, 2.0);
        float3 recvP = float3(0.0, 0.0, 5.7);
        bool pdfOk = true, surfOk = true;
        [unroll] for (uint ri = 0; ri < 2; ri++) {
            float roughTest = ri == 0 ? 0.14 : 0.85;
            TubeDistribution dist = makeTubeDistribution(tube, recvP, up, roughTest, true);
            float invSum = 0.0;
            [loop] for (uint j = 0; j < 256; j++) {
                float2 uv = float2(frac(float(j) * 0.618034), (float(j) + 0.5) / 256.0);
                TubeSample ts = sampleTube(dist, uv);
                invSum += rcp(max(ts.pdfS, 1e-12));
                float3 q = dist.c0 + dist.axis * ts.s;
                float3 off = ts.surfacePt - q;
                surfOk = surfOk && all(isfinite(ts.surfacePt))
                    && abs(length(off) - dist.radius) < 1e-3 && dot(off, q) <= 1e-3;
            }
            float span = dist.sMax - dist.sMin;
            pdfOk = pdfOk && dist.valid && abs((invSum / 256.0) / span - 1.0) < 0.015;
        }
        // Axial view (receiver on the tube axis beyond one end) must stay finite.
        TubeDistribution axialDist = makeTubeDistribution(tube, float3(8.0, 3.3, 0.0), float3(-1, 0, 0), 0.2, true);
        TubeSample axialTs = sampleTube(axialDist, float2(0.25, 0.25));
        r[284] = pdfOk && surfOk && axialDist.valid && all(isfinite(axialTs.surfacePt)) && axialTs.pdfS > 0.0;

        // Horizon clipping trims below `-radius` for opaque PBR and rejects fully buried tubes.
        GpuLight vert = tube;
        vert.pos_and_range = float4(0.0, 0.5, 4.0, 12.0);
        vert.dir_and_type = float4(0.0, 1.0, 0.0, 5.0);
        vert.shape_params = float4(0.2, 4.0, 0.0, 2.0);
        TubeDistribution clipped = makeTubeDistribution(vert, float3(0, 0, 1), up, 0.2, true);
        TubeDistribution unclipped = makeTubeDistribution(vert, float3(0, 0, 1), up, 0.2, false);
        GpuLight buried = vert;
        buried.pos_and_range = float4(0.0, -3.0, 4.0, 12.0);
        TubeDistribution dead = makeTubeDistribution(buried, float3(0, 0, 1), up, 0.2, true);
        r[285] = clipped.valid && abs(clipped.sMin - (-0.7)) < 1e-4 && abs(clipped.sMax - 2.0) < 1e-4
            && unclipped.valid && abs(unclipped.sMin - (-2.0)) < 1e-4 && !dead.valid;
    }
    // At a 16x16 viewport corner the jittered hit can leave the viewport
    // while the displayed center is still inside, and vice versa.
    float2 corner = float2(-1, 1);
    float2 pixelCenter = corner * (15.0 / 16.0);
    float2 outward = corner / 32.0;
    float4 hitOutside = float4(corner * (65.0 / 16.0), 0.1, 4.0);
    float4 hitInside = float4(corner * (63.0 / 16.0), 0.1, 4.0);
    r[286] = all(displayMotion(pixelCenter, outward, hitOutside) == float3(-corner * (3.0 / 128.0), 4.0));
    r[287] = all(displayMotion(pixelCenter, -outward, hitInside) == 0);
    brickVisibilityContracts(r + 288, pc.output + 2304);
    r[384]=svtTileKey(0,0,0,0);
    r[385]=svtTileKey(18,0,32,0);
    r[386]=svtTileKey(124,1,0,63);
    r[387]=svtTileKey(2047,7,127,127);
    r[388]=svtTileKey(0,0,128,0);

}
