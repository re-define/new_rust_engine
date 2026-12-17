// One 8x8 footprint classifies disocclusion and estimates the directional
// BRDF. Sharing this read also feeds adaptive world-probe tile requests.
groupshared DiffuseSH normals[PROBE_RAYS];
groupshared uint newPixels[PROBE_RAYS];

DiffuseSH neighborSH(GpuCamera cam,Probe p,uint lane,out uint young) {
    young=0;
    int2 extent=int2(cam.screen_and_counts.xy);
    int2 offset=lane==36?int2(0):(2*int2(lane&7,lane>>3)-7)*int(PROBE_SPACING/8);
    uint2 px=uint2(clamp(int2(seedPixel(p,extent.x))+offset,0,extent-1));
    Surface s;
    if(!loadSurface(cam,px,s))return (DiffuseSH)0;
    float error=dot(s.p-p.position,s.n)/p.depth;
    if(lane!=36 && exp2(-10000.*error*error)<=0.01)return (DiffuseSH)0;
    float4 motion=gTextures[pc.motion].Load(int3(px,0));
    GatherHistory old=reprojectGather(cam,px,s,motion,historyLighting(cam,s.p));
    young=uint(!old.valid || old.state.frames<4);
    if(s.shading==SHADING_FOLIAGE) {
        // No preferred hemisphere for thin two-sided leaves. This is the
        // isotropic component of the normalized three-band projection.
        DiffuseSH sphere=(DiffuseSH)0;
        sphere.first.w=1;
        sphere.diagonal=1./3.;
        return sphere;
    }
    return projectDiffuse(s.n,1);
}
[shader("compute")]
[numthreads(64,1,1)]
void cs_brdf(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 grid=probeGrid(cam.screen_and_counts.xy);
    uint index=linearGroup(group);
    if(index>=probeCapacity(grid))return;
    Probe* probes=(Probe*)pc.probes;
    Probe p=probes[index];
    if(p.depth<=0)return;
    uint young;
    normals[lane]=neighborSH(cam,p,lane,young);
    newPixels[lane]=young;
    GroupMemoryBarrierWithGroupSync();
    [unroll]for(uint step=32;step!=0;step>>=1) {
        if(lane<step) {
            normals[lane]=addDiffuse(normals[lane],normals[lane+step]);
            newPixels[lane]+=newPixels[lane+step];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if(lane==0) {
        DiffuseSH sh=normals[0];
        if(newPixels[0]>=0.4*sh.first.w)probes[index].flagsAndSpeed=p.flagsAndSpeed|PROBE_YOUNG;
        if(foliageProbe(p))sh.first.w=-sh.first.w;
        probeDistributions(pc.rayLights)[index]=sh;
    }
}
