// GPU contracts for the projected emitter and visibility interval.
void emitterContracts(uint* r) {
    uint2 rank=uint2(53,180);
    uint quadrants=0;
    uint2 axes=0;
    bool balanced=true;
    [unroll]for(uint i=0;i<4;i++) {
        float2 uv=emitterStratum(rank,i);
        uint2 halfIndex=uint2(uv*2);
        quadrants|=1u<<(halfIndex.x+2*halfIndex.y);
        axes|=1u<<uint2(4*uv);
        balanced=balanced && all(uv+emitterStratum(rank,i^1u)==1);
    }
    r[0]=quadrants==15 && all(axes==15) && balanced;
    float3 center=float3(1,4,-3);
    r[1]=all(sampleSphereVector(center,0,0.3)==center) &&
        abs(length(sampleSphereVector(center,2,0.5))+2-length(center))<1.e-4;
    r[2]=abs(length(sampleSphereVector(0,1,0.25))-1.0)<1.e-5;
    bool nearest=true,safe=true;
    float3 axis=normalize(center);
    [loop]for(uint k=0;k<64;k++) {
        float2 u=(float2(k%8,k/8)+0.5)/8.;
        float3 p=sampleSphereVector(center,2,u);
        nearest=nearest && dot(p-center,p)<0 && abs(length(p-center)-2)<1.e-4;
        safe=safe && length(cross(normalize(p),axis))<=2/length(center);
    }
    r[3]=nearest && safe;
    SphericalRectangle a=angularBounds(0,1,1);
    r[4]=abs(a.area-2.0943951)<1.e-5 && length(sampleRectangle(a,0.5))<1.e-5;
    SphericalRectangle b=angularBounds(float2(2.4,1.2),float2(0.9,0.1),2);
    float first=sampleRectangle(b,0).x;
    bool monotone=true,bounds=true;
    float residual=0;
    [loop]for(int i=0;i<64;i++) {
        float2 u=float2((float(i)+0.5)/64.,(63.5-float(i))/64.);
        float2 xy=sampleRectangle(b,u);
        bounds=bounds && all(xy>=b.lower) && all(xy<=b.upper);
        monotone=monotone && xy.x>=first;
        first=xy.x;
        float2 sine=xy.x*rsqrt(b.height*b.height+xy.x*xy.x)*b.edge;
        float2 angle=asin(sine);
        float x=(angle.x+angle.y-b.start)/b.area;
        float2 v=float2(b.lower.y,b.upper.y);
        v*=rsqrt(v*v+(xy.x*xy.x+b.height*b.height));
        float y=(xy.y*rsqrt(dot(xy,xy)+b.height*b.height)-v.x)/(v.y-v.x);
        residual=max(residual,max(abs(x-u.x),abs(y-u.y)));
    }
    r[5]=bounds && monotone && residual<0.0002;
    SphericalRectangle farRect=angularBounds(float2(0.25,-0.4),float2(0.6,0.2),5000);
    r[6]=farRect.area<.001 && distance(sampleRectangle(farRect,0.75),float2(0.55,-0.3))<1.e-4;
    float3 tube=capsuleVector(float3(0,0,4),float3(0,1,0),0.2,1.0,0.5);
    float3 axial=capsuleVector(float3(0,0,4),float3(0,0,1),0.2,1.0,0.5);
    float3 corner=capsuleVector(float3(0,0,4),float3(0,1,0),0.2,1.0,float2(0.01,0.01));
    r[7]=distance(tube,float3(0,0,3.8))<1.e-4 && distance(axial,float3(0,0,2.8))<1.e-4 && length(corner)>2.5;
    GpuLight l=(GpuLight)0;
    l.dir_and_type=float4(0,0,-1,3);
    l.pos_and_range=float4(0,0,4,10);
    l.shape_params=float4(2,1,0,0);
    float radius;
    float3 point=sampleEmitter(l,0,0.5,radius);
    r[8]=abs(radius-sqrt(1.25))<1.e-5 && distance(point,l.pos_and_range.xyz)<1.e-5;
    l.dir_and_type.w=4;
    float3 disk=sampleEmitter(l,0,float2(.5,1.),radius);
    r[9]=radius==2 && disk.z==4 && abs(length(disk.xy)-2)<1.e-5;
}
