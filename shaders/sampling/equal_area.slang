#ifndef EQUAL_AREA_INCLUDED
#define EQUAL_AREA_INCLUDED

// Octahedral equal-area coordinates. Radius sets the spherical cap area,
// the fractional travel along a quadrant sets longitude. Unlike normal
// packing, each equal area of the square has equal solid angle on S².
float2 octSigns(float2 v) { return float2(v.x<0?-1:1,v.y<0?-1:1); }
float3 equalAreaDirection(float2 uv) {
    float2 p=uv*2-1;
    float2 a=abs(p);
    float h=1-a.x-a.y;
    float r=1-abs(h);
    float phi=0.7853981633974483*(1+(a.y-a.x)/max(r,1.e-8));
    float s,c;
    sincos(phi,s,c);
    float xy=r*sqrt(max(0.0,2-r*r));
    return float3(float2(c,s)*octSigns(p)*xy,(h<0?-1:1)*(1-r*r));
}
float2 equalAreaUV(float3 d) {
    // Parallax-corrected vectors carry a distance, unlike unit normals.
    // Normalization must precede the spherical cap transform.
    d*=rsqrt(max(dot(d,d),1.e-20));
    float r=sqrt(saturate(1-abs(d.z)));
    float y=r>0?r*(0.6366197723675813*atan2(abs(d.y),abs(d.x))):0;
    float2 a=float2(r-y,y);
    if(d.z<0)a=1-a.yx;
    return saturate(0.5+0.5*a*octSigns(d.xy));
}
uint equalAreaIndex(float3 direction,uint side) {
    uint2 cell=min(uint2(equalAreaUV(direction)*side),side-1u);
    return cell.x+cell.y*side;
}
// Fold a one-texel halo across the octahedral seam. Crossing a side
// reverses its tangent axis. Crossing a corner folds both axes.
uint equalAreaNeighbor(int2 p,int side) {
    if(p.x<0 || p.x>=side)p=int2(p.x<0?0:side-1,side-1-p.y);
    if(p.y<0 || p.y>=side)p=int2(side-1-p.x,p.y<0?0:side-1);
    return uint(p.x+p.y*side);
}
float3 equalAreaCenter(uint lane,uint side) {
    return equalAreaDirection((float2(lane%side,lane/side)+0.5)/float(side));
}
#endif
