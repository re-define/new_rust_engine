#ifndef SAMPLING_DISTRIBUTION_INCLUDED
#define SAMPLING_DISTRIBUTION_INCLUDED
#include "sequence.slang"
float lightLuma(float3 v) { return dot(v,float3(0.2126,0.7152,0.0722)); }

float varianceGI(float4 signal) {
    float l=lightLuma(signal.rgb);
    return max(0,signal.w-l*l);
}

// A density need not integrate to one. Keep its measure and normalizer
// together until a probability is required by a sampler or MIS.
struct Distribution {
    float mass, total;
    float pdf() { return total>0?mass/total:0; }
    float inversePdf() { return mass>0?total/mass:0; }
};
float balanceMIS(float a,float b) {
    Distribution d={a,a+b};
    return d.pdf();
}
// Up to four stratified positions in a streaming CDF. Each coordinate is
// conditional on the interval still containing its sample.
struct StratifiedCdf4 {
    uint4 id;
    float4 mass, coordinate;
    float total;
};
StratifiedCdf4 stratifiedCdf4(float phase,uint count=4) {
    StratifiedCdf4 s=(StratifiedCdf4)0;
    s.coordinate=stratified4(phase,count);
    return s;
}
void appendMass(inout StratifiedCdf4 s,uint id,float mass) {
    if(mass<=0)return;
    float next=s.total+mass;
    float boundary=balanceMIS(s.total,mass);
    bool4 replace=s.coordinate>=boundary;
    float4 lower=s.coordinate/max(boundary,1e-20);
    float4 upper=(s.coordinate-boundary)/max(1.0-boundary,1e-20);
    s.coordinate=clamp(select(replace,upper,lower),0,asfloat(0x3f7fffffu));
    s.id=select(replace,id.xxxx,s.id);
    s.mass=select(replace,mass.xxxx,s.mass);
    s.total=next;
}

float mixturePdf(float a,float b,float probabilityB) {
    return lerp(a,b,saturate(probabilityB));
}
float cosinePdf(float3 n,float3 d) {
    return max(0,dot(n,d))*0.3183098861837907;
}
float logImportance(float energy) {
    // Preserve the slope when 1+energy would round to one.
    return energy<0.001?1.442695*energy:log2(1+energy);
}

// Three-band diffuse transfer. The symmetric quadratic's trace is one,
// so these Cartesian moments encode the nine real SH coefficients.
struct DiffuseSH {
    float4 first;     // sum(w*n), sum(w)
    float3 diagonal;  // sum(w*n²)
    float3 mixed;     // sum(w*nx*ny, w*ny*nz, w*nz*nx)
};
DiffuseSH* probeDistributions(uint64_t buffer) {
    static_assert(sizeof(DiffuseSH)==STRIDE_PROBE_SH, "Screen BRDF stride differs from host");
    return (DiffuseSH*)buffer;
}
DiffuseSH projectDiffuse(float3 n,float w) {
    DiffuseSH sh;
    sh.first=float4(n,1)*w;
    sh.diagonal=w*n*n;
    sh.mixed=w*n*n.yzx;
    return sh;
}
DiffuseSH addDiffuse(DiffuseSH a,DiffuseSH b) {
    a.first+=b.first;
    a.diagonal+=b.diagonal;
    a.mixed+=b.mixed;
    return a;
}
float diffuseDensity(DiffuseSH sh,float3 d) {
    // Projection of max(0, dot(n,d)) on P0, P1, P2, relative to uniform.
    float quadratic=dot(sh.diagonal,d*d)+2*dot(sh.mixed,d*d.yzx);
    float flux=0.5*dot(sh.first.xyz,d)+0.46875*quadratic;
    return max(0.0,4*(0.09375+flux/max(sh.first.w,1.e-5)));
}
float lightingDensity(float3 radiance) {
    // Compress exceptional peaks for allocation only. Never replace a
    // measured RGB value with the guide or attenuate a dark direction.
    float peak=max(radiance.x,max(radiance.y,radiance.z));
    return sqrt(0.001+max(lightLuma(radiance),0.25*peak));
}
// The lighting field is a relative PDF over equal-area cells. Treat
// unobserved mass as uniform, keep non-negligible BRDF lobes alive even
// when every previous light sample in that direction was black.
float jointDensity(float brdf,float light,float meanLight) {
    if(meanLight<=1.e-6)return brdf;
    float relative=max(0.,light)/meanLight;
    return max(brdf*relative,brdf>=0.1?0.1:0.);
}
float probeDensity(float brdf,float2 observed,float2 total) {
    float mean=total.x/max(total.y,1.e-6);
    return jointDensity(brdf,observed.x+mean*saturate(1.-observed.y),mean);
}
#endif
