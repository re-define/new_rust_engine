#include "sampling/irradiance.slang"
#include "lighting/radiance/field_sampling.slang"

struct FieldEstimate {float4 radiance; float inverseHit;};

// Octahedral wrapping is applied per tap. Never interpolate across a
// physically adjacent page, whose world location can be arbitrary.
struct FieldFootprint {
    int2 lo;
    float2 f;
    uint tap(uint side,uint j,out float weight) {
        int2 offset=int2(j,j>>1)&1;
        float2 tent=1-abs(float2(offset)-f);
        weight=tent.x*tent.y;
        return equalAreaNeighbor(lo+offset,side);
    }
};
FieldFootprint fieldFootprint(float3 d,uint side) {
    float2 q=equalAreaUV(d)*side-0.5;
    FieldFootprint foot={int2(floor(q)),frac(q)};
    return foot;
}
float2 fieldMoments(RcPage* page,float3 d) {
    FieldFootprint taps=fieldFootprint(d,FIELD_RES);
    float2 moments=0;
    [unroll]for(uint j=0;j<4;j++) {
        float w;
        uint index=taps.tap(FIELD_RES,j,w);
        moments+=w*unpackPair(page->moments[index]);
    }
    return moments;
}
FieldEstimate fieldIrradiance(RcPage* page,FieldFootprint taps) {
    FieldEstimate e=(FieldEstimate)0;
    [unroll]for(uint j=0;j<4;j++) {
        float w;
        uint index=taps.tap(FIELD_IRR_RES,j,w);
        uint2 packed=page->irradiance[index];
        float2 guide=unpackPair(packed.y);
        e.radiance+=w*float4(unpackRadiance(packed.x),guide.y);
        e.inverseHit+=w*guide.x;
    }
    return e;
}
bool interpolateField(GpuCamera cam,uint64_t data,uint2 px,float3 p,float3 n,out FieldEstimate result) {
    result=(FieldEstimate)0;
    RcRegion region;
    float3 sample;
    if(!fieldRegion(cam,px,p,n,region,sample))return false;
    FieldFootprint normal=fieldFootprint(n,FIELD_IRR_RES);
    float invStep=1.0/rcStep(region.level);
    float total=0;
    [loop]for(uint j=0;j<8;j++) {
        int3 offset=rcCorner(j);
        int3 coord=region.cell+offset;
        uint physical=rcReady(data)[rcIndex(coord,region.level)];
        if(physical==0)continue;
        RcPage* page=rcPage(data,physical);
        float4 relocation=page->relocation;
        float3 origin=rcLocation(cam,coord,region.level)+relocation.xyz;
        float3 delta=sample-origin;
        float d=length(delta);
        float2 moments=fieldMoments(page,d>1.e-6?delta:-n);
        float visibility=fieldVisibility(moments,d*invStep);
        float cosine=dot(origin-p,n)/max(length(origin-p),1.e-6);
        float w=fieldWeight(cosine,visibility,relocation.w)*probeTrilinear(region.fraction,offset);
        FieldEstimate e=fieldIrradiance(page,normal);
        result.radiance+=w*e.radiance;
        result.inverseHit+=w*e.inverseHit;
        total+=w;
    }
    // Normalizing a set of entirely invalid or blocked probes would undo
    // their occlusion. Let the validated receiver/history fill that hole.
    if(total<0.002)return false;
    result.radiance/=total;
    result.inverseHit/=total;
    return true;
}
