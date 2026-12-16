// position.w is a surface signature. normal.w is positive view depth.
// Before tracing, radiance carries the seed, then the scheduled ray range.
struct Probe {
    float4 position, normal, radiance;
};
float probeWidth(GpuCamera cam,float z) {
    return max(0.003,16*z/(abs(cam.proj[1][1])*cam.screen_and_counts.y));
}

// Measure coverage in projected probe spacings. Plane error in both
// directions prevents a grazing face supporting the surface behind it.
float surfaceWeight(float3 pos,float3 n,float tag,float width,Probe p) {
    if(tag!=p.position.w || p.normal.w<=0)return 0;
    float3 d=p.position.xyz-pos;
    float plane=max(abs(dot(d,n)),abs(dot(d,p.normal.xyz)));
    float cosine=saturate(dot(n,p.normal.xyz));
    float attenuation=(2.5*plane+0.20*length(d))/width;
    return cosine*cosine*cosine*exp2(-attenuation);
}
float seedSupport(Probe test,Probe sample,float spacing) {
    return surfaceWeight(test.position.xyz,test.normal.xyz,test.position.w,spacing,sample);
}
bool redundantSeed(Probe current,Probe neighbor,float spacing,float2 delta) {
    return dot(delta,delta)<0.95 && seedSupport(current,neighbor,spacing)>0.68;
}

// Only irradiance can cross an instance boundary. A strict two-sided
// plane test handles coplanar pieces of one floor without bridging corners.
float coplanarSupport(float3 pos,float3 n,float width,Probe p) {
    if(p.normal.w<=0)return 0;
    float3 d=p.position.xyz-pos;
    float cosine=dot(n,p.normal.xyz);
    float d2=dot(d,d)/(width*width);
    if(cosine<0.965 || d2>=2.25)return 0;
    float error=max(abs(dot(d,n)),abs(dot(d,p.normal.xyz)));
    float tolerance=clamp(width*0.045,0.002,0.035);
    float plane=saturate(1-error/tolerance);
    return plane*plane*saturate((cosine-0.965)/0.035)*saturate(1-d2/2.25);
}

// One packed word per ray. Keep the lane index and the full stratification
// count when a wave packs jobs from different probes next to each other.
uint rayJob(uint probe,uint count,uint sampleIndex) {
    return (probe<<4)|((count-1)<<2)|sampleIndex;
}
uint3 decodeJob(uint word) {return uint3(word>>4,((word>>2)&3u)+1u,word&3u);}

// Spill very large indirect workloads into y on Vulkan implementations
// guaranteeing only 65535 groups per dimension.
uint probeThread(uint3 id) {
    return id.x+id.y*(PROBE_ROW_GROUPS*64u);
}
