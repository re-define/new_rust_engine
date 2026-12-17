#ifndef SAMPLE_MICROFACET_INCLUDED
#define SAMPLE_MICROFACET_INCLUDED
// Sample the GGX distribution of normals visible to v. Stretch into
// unit-roughness space, sample the projected disk, then undo the stretch.
float3 visibleGgxNormal(float3 v,float2 alpha,float2 u) {
    float3 eye=normalize(float3(alpha*v.xy,max(1.e-5,v.z)));
    float len2=dot(eye.xy,eye.xy);
    float3 x=len2>1.e-8?float3(-eye.y,eye.x,0)*rsqrt(len2):float3(1,0,0);
    float3 y=cross(eye,x);
    float phi=6.283185307*u.y;
    float2 d=sqrt(u.x)*float2(cos(phi),sin(phi));
    d.y=lerp(sqrt(saturate(1-d.x*d.x)),d.y,0.5*(1+eye.z));
    float3 h=x*d.x+y*d.y+eye*sqrt(saturate(1-dot(d,d)));
    return normalize(float3(h.xy*alpha,max(h.z,1.e-6)));
}
float3 sampleGgxReflection(float3 n,float3 v,float3 tangent,float anisotropy,float rough,float2 u) {
    float3 t=tangent-dot(tangent,n)*n;
    if(dot(t,t)<1e-6)t=cross(abs(n.y)>0.99?float3(1,0,0):float3(0,1,0),n);
    t=normalize(t);
    float3 b=cross(n,t);
    float aspect=sqrt(1-0.9*saturate(abs(anisotropy)));
    float2 alpha=max(rough*rough*float2(rcp(aspect),aspect),0.0001);
    if(anisotropy<0)alpha=alpha.yx;
    float3 local=float3(dot(v,t),dot(v,b),dot(v,n));
    float3 h=visibleGgxNormal(local,alpha,u);
    return reflect(-v,t*h.x+b*h.y+n*h.z);
}
#endif
