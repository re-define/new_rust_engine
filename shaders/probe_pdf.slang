#ifndef PROBE_PDF_INCLUDED
#define PROBE_PDF_INCLUDED
// Three-band diffuse transfer. The symmetric quadratic's trace is one,
// so these Cartesian moments encode the nine real SH coefficients.
struct DiffuseSH {
    float4 first;     // sum(w*n), sum(w)
    float3 diagonal;  // sum(w*n²)
    float3 mixed;     // sum(w*nx*ny, w*ny*nz, w*nz*nx)
};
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
float jointDensity(float brdf,float light,float meanLight) {
    float relative=light/max(meanLight,1.e-6);
    return brdf*lerp(0.15,1.0,min(relative,4.0));
}
bool canDonate(float cosine,float relativeDensity) {
    // On the 8x8 equal-area chart all points in a cell lie within 30
    // degrees of its center. Retain horizon cells even with a low PDF.
    return cosine < -0.5 && relativeDensity<0.1;
}
#endif
