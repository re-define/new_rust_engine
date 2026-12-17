#ifndef SCREEN_IRRADIANCE_INCLUDED
#define SCREEN_IRRADIANCE_INCLUDED

// Nine real SH coefficients stored as equivalent Cartesian moments.
// The last diagonal equals the constant coefficient minus the first two.
// Domain is S², coefficients are means of radiance over equal-area bins.
struct DirectionMoments {
    float3 dc;
    float3 x,y,z;
    float3 xx,yy,xy,yz,zx;

    // Lambert transfer through l=2 divided by pi. For a unit impulse in d
    // this is 1 + 2 dot(d,n) + 1.25 P2(dot(d,n)). Clamp only after summation.
    float3 diffuse(float3 n) {
        float3 zz=dc-xx-yy;
        float3 linear=x*n.x+y*n.y+z*n.z;
        float3 squared=xx*(n.x*n.x)+yy*(n.y*n.y)+zz*(n.z*n.z);
        squared+=2.*(xy*(n.x*n.y)+yz*(n.y*n.z)+zx*(n.z*n.x));
        return max(0,0.375*dc+2.*linear+1.875*squared);
    }
};
DirectionMoments projectDirections(float3 radiance,float3 d) {
    DirectionMoments m;
    m.dc=radiance;
    m.x=radiance*d.x; m.y=radiance*d.y; m.z=radiance*d.z;
    m.xx=m.x*d.x; m.yy=m.y*d.y;
    m.xy=m.x*d.y; m.yz=m.y*d.z; m.zx=m.z*d.x;
    return m;
}
DirectionMoments addMoments(DirectionMoments a,DirectionMoments b) {
    a.dc+=b.dc;
    a.x+=b.x; a.y+=b.y; a.z+=b.z;
    a.xx+=b.xx; a.yy+=b.yy;
    a.xy+=b.xy; a.yz+=b.yz; a.zx+=b.zx;
    return a;
}
// Each 6x6 equal-area irradiance chart has a folded one-texel border.
// All four bilinear taps stay on the same chart, including at the poles.
static const uint GI_INTERIOR=6;
static const uint GI_EDGE=GI_INTERIOR+2;
struct IrradianceTile { uint texel[GI_EDGE*GI_EDGE]; };
float3 irradianceAxis(uint lane) {
    int2 xy=int2(lane%GI_EDGE,lane/GI_EDGE)-1;
    return equalAreaCenter(equalAreaNeighbor(xy,GI_INTERIOR),GI_INTERIOR);
}
struct IrradianceLookup {
    uint index;
    float2 f;
};
IrradianceLookup irradianceLookup(float3 n) {
    float2 uv=saturate(equalAreaUV(n))*GI_INTERIOR+0.5;
    IrradianceLookup lookup={uint(uv.x)+uint(uv.y)*GI_EDGE,frac(uv)};
    return lookup;
}
float3 readIrradiance(uint64_t buffer,uint slot,IrradianceLookup tap) {
    uint* texel=(uint*)((IrradianceTile*)buffer+slot)+tap.index;
    float3 a=lerp(unpackRadiance(texel[0]),unpackRadiance(texel[1]),tap.f.x);
    float3 b=lerp(unpackRadiance(texel[GI_EDGE]),unpackRadiance(texel[GI_EDGE+1]),tap.f.x);
    return lerp(a,b,tap.f.y);
}
#endif
