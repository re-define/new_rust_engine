// Verify both the Cartesian representation and the finite equal-area grid.
void irradianceContracts(uint* r) {
    float3 white=float3(1,2,3);
    DirectionMoments field=(DirectionMoments)0;
    [loop]for(uint i=0;i<64;i++) {
        field=addMoments(field,projectDirections(white/64,equalAreaCenter(i,8)));
    }
    float3 normal=normalize(float3(.123,-.47,.71));
    DirectionMoments collimated=projectDirections(white,normal);
    r[0]=all(abs(collimated.diffuse(normal)-4.25*white)<1.e-4);
    r[1]=all(collimated.diffuse(-normal)<collimated.diffuse(normal)*0.1);
    float3 orthogonal=normalize(cross(normal,float3(0,1,0)));
    r[2]=distance(collimated.diffuse(orthogonal),white*0.375)<1.e-4;
    bool energy=true,inside=true,axes=true;
    [loop]for(uint lane=0;lane<64;lane++) {
        float3 n=irradianceAxis(lane);
        energy=energy && all(abs(field.diffuse(n)/white-1.)<.023);
        axes=axes && abs(length(n)-1.)<0.0001;
        IrradianceLookup tap=irradianceLookup(n);
        inside=inside && tap.index+GI_EDGE+1<64 && all(tap.f>=0) && all(tap.f<=1);
    }
    r[3]=energy && axes && inside;
    r[4]=distance(irradianceAxis(0),irradianceAxis(54))<1.e-4 &&
        distance(irradianceAxis(1),irradianceAxis(14))<1.e-4 &&
        distance(irradianceAxis(63),irradianceAxis(9))<1.e-4;
    IrradianceLookup north=irradianceLookup(float3(0,0,1));
    IrradianceLookup south=irradianceLookup(float3(0,0,-1));
    r[5]=north.index==27 && all(north.f==.5) && south.index+9<64;
    DirectionMoments joined=addMoments(projectDirections(white,normal),
                                        projectDirections(white,-normal));
    r[6]=distance(joined.diffuse(normal),joined.diffuse(-normal))<1.e-4;
    bool quantized=true;
    [loop]for(uint k=0;k<=4;k++) {
        float f=float(k)*.25;
        DirectionBin bin=encodeBin(white,200,1,f);
        quantized=quantized && binArea(bin)==1 && movingArea(bin)==f && hitDistance(bin)==200;
    }
    r[7]=quantized;
    DirectionBin overlap=encodeBin(white,50,2.75,1.25);
    r[8]=binArea(overlap)==2.75 && movingArea(overlap)==1.25;
    r[9]=scatterBin(0,0,float2(.1,.1),.9)==63 &&
         scatterBin(16,0,float2(.1,.5),.9)==40 &&
         scatterBin(23,0,float2(.9,.5),.05)==47;
    r[10]=scatterBin(18,1,0.5,.875)==9 && scatterBin(18,4,0.5,.125)==27;
    bool centers=true;
    [loop]for(uint i=0;i<64;i++)centers=centers && scatterBin(i,0,0.5,0.5)==i;
    r[11]=centers && probeHitAgreement(normal,normal,1,1)>0.99;
}

void gatherContracts(uint* r) {
    GatherState young=(GatherState)0;
    GatherState old={10,0};
    r[0]=packGatherState(young)==0 && unpackGatherState(packGatherState(old)).frames==10;
    GatherState tiny={0.5,0.001};
    r[1]=unpackGatherState(packGatherState(tiny)).fast>0 && gatherFastRate(0.01)==0;
    r[2]=abs(gatherFastRate(0.06)-0.5)<1.e-5 && gatherFastRate(1)==GATHER_FAST_LIMIT;
    GatherState event=advanceGather(old,0.2);
    r[3]=abs(event.frames-1)<1.e-5 && abs(gatherAlpha(event.frames,true)-0.5)<1.e-5;
    GatherState tail=advanceGather(unpackGatherState(packGatherState(event)),0);
    r[4]=tail.fast==0 && abs(tail.frames-1)<1.e-5 &&
        abs(advanceGather(tail,0).frames-2)<1.e-5;
    r[5]=advanceGather(old,0).frames==10 && gatherAlpha(0,true)==1 && gatherAlpha(0,false)==1;
    r[6]=gatherAlpha(10,false)<gatherAlpha(10,true) && abs(gatherAlpha(5,false)-1./21)<1.e-5;
    float base=gatherDepthTolerance(10,1,false,0.5);
    r[7]=abs(base-0.1)<1.e-5 && abs(gatherDepthTolerance(10,1,true,0.5)-3*base)<1.e-5 &&
        abs(gatherDepthTolerance(10,0,false,0.5)-10*base)<1.e-5;
    r[8]=gatherDepthTolerance(10,1,false,0.1)<base && gatherDepthTolerance(10,1,false,0.9)>base;
    r[9]=!movingPath(0.12,0.12,1) && movingPath(0.03,0,1) && !movingPath(0.03,0,10);
    uint4 a=encodeGatherPixel(float3(3,1,5),10,2048,old,false,11);
    uint4 b=encodeGatherPixel(float3(2,1,3),10.25,2048,young,false,11);
    uint4 c=encodeGatherPixel(float3(1,1,4),10,2048,old,true,11);
    uint4 d=encodeGatherPixel(float3(0,1,5),10,2048,old,false,12);
    r[10]=gatherSurfaceTap(a,2048,false,10,0.1,11) && !gatherSurfaceTap(a,2047,false,10,0.1,11);
    r[11]=!gatherSurfaceTap(b,2048,false,10,0.1,11) && gatherSurfaceTap(b,2048,false,10,0.3,11);
    r[12]=!gatherSurfaceTap(c,2048,false,10,0.1,11) && gatherSurfaceTap(c,2048,true,10,0.1,11);
    r[13]=!gatherSurfaceTap(d,2048,false,10,0.1,11) && all(encodeGatherPixel(2,0,1,old,true,1)==0);
    r[14]=unpackPair(a.y).x==5 && unpackGatherState(a.y>>16).frames==10;
}

// A sparse table with three rows and one previous pose. The extra index
// is alignment padding. Slot one rotates +90 degrees about Z and translates.
void motionContracts(uint* r,uint64_t table) {
    *(uint2*)table=uint2(3,4);
    *(uint4*)(table+64)=uint4(0,1,0,0);
    uint64_t expected=table+80;
    float4* m=(float4*)expected;
    m[0]=float4(-1,-1,0,2);
    m[1]=float4(1,-1,0,-1);
    m[2]=float4(0,0,0,3);
    uint64_t rows=rayMotionRows(table,1);
    r[0]=rayMotionRows(table,0)==0 && rows==expected;
    r[1]=rayMotionRows(table,2)==0 && rayMotionRows(table,3)==0 && rayMotionRows(table,4)==0;
    float3x3 basis=float3x3(1,0,0, 0,1,0, 0,0,1);
    float3 p=float3(2,5,3),d=float3(3,-2,1);
    r[2]=all(rayDisplacement(0,basis,p,0)==0);
    r[3]=all(rayDisplacement(expected,basis,p,0)==float3(-5,-4,3));
    r[4]=all(rayDisplacement(expected,basis,p,d)==float3(-3,-1,4));
    basis=float3x3(0,-2,0, 2,0,0, 0,0,2);
    r[5]=all(rayDisplacement(0,basis,p,d)==float3(4,6,2));
}
