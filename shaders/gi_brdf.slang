// Resolve the receiver footprint once. Both the screen ray scheduler
// and the world-space probe tile allocator read this same distribution.
groupshared DiffuseSH normals[PROBE_RAYS];
// Reject unrelated depth layers before projecting the local normal field.
// The seed itself guarantees support even on a wire or a silhouette.
DiffuseSH neighborSH(GpuCamera cam,Probe p,uint lane) {
    uint2 extent=cam.screen_and_counts.xy;
    int2 px=int2(seedPixel(p,extent.x))+2*int2(lane&7,lane>>3)-8;
    if(lane==36)return projectDiffuse(p.normal.xyz,1);
    Surface s;
    if(any(px<0) || any(px>=int2(extent)) || !loadSurface(cam,uint2(px),s) || !any(s.diffuse>0))
        return (DiffuseSH)0;
    float3 d=s.p-p.position.xyz;
    float width=probeWidth(cam,p.normal.w);
    float plane=max(abs(dot(d,p.normal.xyz)),abs(dot(d,s.n)));
    float w=saturate(1-plane/max(0.008,0.15*width));
    w*=saturate(1-dot(d,d)/(2.25*width*width));
    w*=saturate(2*dot(p.normal.xyz,s.n));
    return projectDiffuse(s.n,w);
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_brdf(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe p=((Probe*)pc.probes)[index];
    if(p.normal.w<=0)return;
    normals[lane]=neighborSH(cam,p,lane);
    GroupMemoryBarrierWithGroupSync();
    [unroll]for(uint step=32;step!=0;step>>=1) {
        if(lane<step)normals[lane]=addDiffuse(normals[lane],normals[lane+step]);
        GroupMemoryBarrierWithGroupSync();
    }
    if(lane==0) {
        DiffuseSH sh=normals[0];
        // Negative weight identifies a two-sided seed for RC. Preserve
        // the actual magnitude when evaluating its screen-side lobe.
        if(asuint(p.radiance.z)!=0)sh.first.w=-sh.first.w;
        probeDistributions(pc.rayLights)[index]=sh;
    }
}
