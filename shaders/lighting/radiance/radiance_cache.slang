#ifndef DIRECTIONAL_CACHE_INCLUDED
#define DIRECTIONAL_CACHE_INCLUDED
#include "lighting/radiance/probe_volume.slang"
bool rcCovered(GpuCamera cam,uint64_t data,float3 p,out RcRegion region) {
    region=(RcRegion)0;
    if(data==0 || !rcRegion(cam,p,region))return false;
    uint live=1;
    [unroll]for(uint i=0;i<8;i++)
        live&=uint(rcReady(data)[rcIndex(region.cell+rcCorner(i),region.level)]!=0);
    return live!=0;
}

struct FarLighting {
    float3 radiance;
    float distance, hitWeight;
};
// Only used for the remainder of an unobstructed ray. Reject corners that
// project into the already tested segment or still contain edited lighting.
// Sky misses have a real interpolation weight, but the ambient pass already
// accounts for their energy. Reflection callers retain their own sky term.
// Reproject onto a sphere centered at the probe to account for parallax.
// Radiance `L` is invariant along a ray (a per-steradian density, not a differential
// measure `L dOmega`), so do NOT multiply radiance by a solid-angle Jacobian.
float3 rcParallax(float3 bias,float3 dir,float radius) {
    float b=dot(dir,bias);
    float h=sqrt(max(0.0,radius*radius-dot(bias,bias)+b*b));
    float t=h-b;
    return bias+dir*t;
}
// One border texel is implicit. Wrapping each bilinear tap across the
// octahedron costs no extra page memory and preserves the south-pole seam.
bool rcInterpolate(GpuCamera cam,uint64_t data,RcRegion region,float3 p,float3 dir,
                   float nearDistance,float extent,bool reflection,out FarLighting result) {
    result=(FarLighting)0;
    float total=0;
    float step=rcStep(region.level);
    [loop]for(uint i=0;i<8;i++) {
        int3 corner=rcCorner(i);
        float w=probeTrilinear(region.fraction,corner);
        if(w<0.001)continue;
        int3 coord=region.cell+corner;
        uint page=rcReady(data)[rcIndex(coord,region.level)];
        if(page==0)continue;
        RcPage* tile=rcPage(data,page);
        float3 origin=rcLocation(cam,coord,region.level);
        float3 projected=rcParallax(p-origin,dir,1.5*rcMinimum(region.level));
        float2 q=equalAreaUV(projected)*RC_RES-0.5;
        int2 lower=int2(floor(q));
        float2 f=frac(q);
        [loop]for(uint j=0;j<4;j++) {
            int2 delta=int2(j,j>>1u)&1;
            float2 aw=1-abs(float2(delta)-f);
            float weight=w*aw.x*aw.y;
            uint ray=equalAreaNeighbor(lower+delta,RC_RES);
            RcRay sample=tile->rays[ray];
            if(sample.depthKey==65535u)continue;
            float d=rcDepth(sample);
            if(d<=0 || d>extent) {total+=weight;continue;}
            float3 hit=origin+d*rcDirection(tile->refined,ray);
            float dist=dot(hit-p,dir);
            if(dist<nearDistance-0.45*step || dist>extent ||
               rcLightTag(cam,hit)!=(sample.depthKey>>16))continue;
            // On surface hits (`d > 0`), `sample.sky` is 2nd-bounce sky reflected off the hit
            // surface (matching WorldCache `l.outgoing` & `irradiance_filter.slang`), never primary sky!
            float3 value=unpackRadiance(sample.bounce)+unpackRadiance(sample.sky);
            result.radiance+=weight*value;
            result.distance+=weight*dist;
            result.hitWeight+=weight;
            total+=weight;
        }
    }
    if(total<0.45)return false;
    result.radiance/=reflection?max(result.hitWeight,0.0001):total;
    result.distance/=max(result.hitWeight,0.0001);
    result.hitWeight/=total;
    return true;
}
#endif
