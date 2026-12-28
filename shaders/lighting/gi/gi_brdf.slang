// One 8x8 footprint classifies disocclusion and estimates the directional
// BRDF. Sharing this read also feeds adaptive world-probe tile requests.
groupshared DiffuseSH waveBrdf[8];
groupshared uint waveYoung[8];
groupshared uint brdfWaves;

DiffuseSH waveSumDiffuse(DiffuseSH s) {
    s.first=WaveActiveSum(s.first);
    s.diagonal=WaveActiveSum(s.diagonal);
    s.mixed=WaveActiveSum(s.mixed);
    return s;
}

DiffuseSH neighborSH(GpuCamera cam,Probe p,uint lane,out uint young) {
    young=0;
    int2 extent=int2(cam.screen_and_counts.xy);
    int2 offset=lane==36?int2(0):(2*int2(lane&7,lane>>3)-7)*int(PROBE_SPACING/8);
    uint2 px=uint2(clamp(int2(seedPixel(p,extent.x))+offset,0,extent-1));
    Surface s;
    if(!loadSurface(cam,px,s) || !any(s.diffuse>0))return (DiffuseSH)0;
    float error=max(abs(dot(s.p-p.position,s.n)),abs(dot(s.p-p.position,p.normal)))/p.depth;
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
    if(lane==0)brdfWaves=0;
    uint young;
    DiffuseSH sh=waveSumDiffuse(neighborSH(cam,p,lane,young));
    uint ySum=WaveActiveSum(young);
    GroupMemoryBarrierWithGroupSync();
    if(WaveIsFirstLane()) {
        uint slot;
        InterlockedAdd(brdfWaves,1u,slot);
        waveBrdf[slot]=sh;
        waveYoung[slot]=ySum;
    }
    GroupMemoryBarrierWithGroupSync();
    if(lane==0) {
        DiffuseSH total=waveBrdf[0];
        uint totalYoung=waveYoung[0];
        [loop]for(uint j=1;j<brdfWaves;j++) {
            total=addDiffuse(total,waveBrdf[j]);
            totalYoung+=waveYoung[j];
        }
        if(totalYoung>=0.4*total.first.w)probes[index].flagsAndSpeed=p.flagsAndSpeed|PROBE_YOUNG;
        if(foliageProbe(p))total.first.w=-total.first.w;
        probeDistributions(pc.rayLights)[index]=total;
    }
}
