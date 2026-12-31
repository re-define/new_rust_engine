float3 leafTransmissionTint(float3 albedo) {
    return saturate(albedo*1.4+0.10);
}

struct Lobes {
    float3 t;
    float f0, coat, coatRough, aniso;
    float transmission, subsurface;
    bool thin;
};
// Material identity is written only for valid surfaces. Never fetch it on sky.
// A 10-bit pool index leaves two 11-bit octahedral coordinates for the tangent.
uint surfaceKey(GpuCamera cam,uint2 px) {
    return ((uint*)cam.surface_bda)[px.x+px.y*cam.screen_and_counts.x];
}
GpuMaterial surfaceMaterial(GpuCamera cam,uint key) {
    return ((GpuMaterial*)cam.cull_materials_bda)[key&1023];
}
Lobes lobes(GpuMaterial m,float3 t) {
    Lobes l;
    l.t = t;
    float r = (m.coat.w-1)/(m.coat.w+1);
    l.f0 = r*r;
    l.coat = m.coat.x;
    l.coatRough = max(m.coat.y,0.06);
    l.aniso = m.coat.z;
    l.transmission = m.medium.x;
    l.subsurface = m.medium.z;
    l.thin = m.medium.w>0;
    return l;
}
// Rigid coverage pairs use the otherwise unused tangent bits to retain
// linear emission alongside a reflective lobe without a second GBuffer.
float3 coverageEmission(GpuMaterial m,uint key) {
    return (m.extra_slots.w&MAT_FLAG_COVERAGE_PAIR)!=0 ?
        m.custom_vec0.rgb*(float(key>>10)/65535.0) : float3(0);
}
Lobes pixelLobes(GpuCamera cam,uint2 px,out float3 emission) {
    uint key = surfaceKey(cam,px);
    GpuMaterial m = surfaceMaterial(cam,key);
    emission=coverageEmission(m,key);
    float3 t = 0;
    if (m.coat.z!=0) t = octDecode(float2(uint2(key>>10,key>>21)&2047u)*(2.0/2047.0)-1);
    return lobes(m,t);
}
Lobes pixelLobes(GpuCamera cam,uint2 px) {
    float3 unused;
    return pixelLobes(cam,px,unused);
}

float schlick(float nv,float f0) {
    float a = saturate(1-nv);
    return f0+(1-f0)*a*a*a*a*a;
}
float3 baseF0(Lobes l,float3 base,float metal) {
    return lerp(float3(l.f0),base,metal);
}
float coatTransmission(Lobes l,float nv) {
    return 1-l.coat*schlick(nv,0.04);
}

// Elliptical Trowbridge-Reitz. Preserve the product of both widths.
// Negative anisotropy rotates the long axis by ninety degrees.
float ellipticalD(float3 n, float3 h, Lobes l, float alpha) {
    float aspect=sqrt(1-0.9*saturate(abs(l.aniso)));
    float2 axes=max(0.002,float2(alpha/aspect,alpha*aspect));
    if(l.aniso<0) axes=axes.yx;
    float2 p=float2(dot(h,l.t),dot(h,cross(n,l.t)))/axes;
    float nh=saturate(dot(n,h));
    float d=dot(p,p)+nh*nh;
    return rcp(max(1e-8,3.14159265*axes.x*axes.y*d*d));
}

float3 layerSpecular(Lobes l,float3 color,float metal,float nv,float rough,uint lut) {
    float2 f=gTextures[lut].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP],float2(saturate(nv),rough),0).rg;
    return baseF0(l,color,metal)*f.x+f.y;
}

float3 reflectedSky(Lobes l,float3 color,float metal,float nv,float rough,float3 dir,uint sky,uint lut) {
    float3 result = sampleSkyPrefilter(sky,dir,rough)*layerSpecular(l,color,metal,nv,rough,lut);
    if (l.coat>0) {
        float2 f=gTextures[lut].SampleLevel(gSamplers[SAMPLER_LINEAR_CLAMP],float2(saturate(nv),l.coatRough),0).rg;
        float3 clear=sampleSkyPrefilter(sky,dir,l.coatRough)*(0.04*f.x+f.y);
        float t=coatTransmission(l,nv);
        result=result*t*t+l.coat*clear;
    }
    return result;
}
float specularOcclusion(float nv,float ao,float rough) {
    return saturate(pow(max(nv+ao,1e-4),exp2(-16.0*rough-1.0))-1.0+ao);
}

float3 evalSkyLightSH(uint64_t sh_bda, float3 n) {
    float4* sh = (float4*)sh_bda;
    float3 res = sh[0].rgb * 0.282095
               + sh[1].rgb * (0.488603 * n.y)
               + sh[2].rgb * (0.488603 * n.z)
               + sh[3].rgb * (0.488603 * n.x)
               + sh[4].rgb * (1.092548 * n.x * n.y)
               + sh[5].rgb * (1.092548 * n.y * n.z)
               + sh[6].rgb * (0.315392 * (3.0 * n.z * n.z - 1.0))
               + sh[7].rgb * (1.092548 * n.x * n.z)
               + sh[8].rgb * (0.546274 * (n.x * n.x - n.y * n.y));
    return max(res, float3(0.008, 0.010, 0.016));
}

// Blend the traced lobe into the prefiltered sky in GGX width (alpha = r^2).
// The compacted trace and world-cache proposals share the same support.
static const float TRACE_ROUGHNESS_LIMIT = 0.38;

float traceWeight(float r) {
    const float full = 0.18;
    return 1.0 - smoothstep(full * full, TRACE_ROUGHNESS_LIMIT * TRACE_ROUGHNESS_LIMIT, r * r);
}
