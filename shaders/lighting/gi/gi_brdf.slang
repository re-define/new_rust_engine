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
    // Test vis64 + gbuf_normal + receiver-plane gate BEFORE loading gbuf_albedo, surfaceKey,
    // GpuMaterial, motion, world_light_grid, or 4-tap temporal history.
    float3 pos;
    if(!reconstructWorldPosFromVis64(cam,pc.vis,px,uint2(extent),pos))return (DiffuseSH)0;
    float3 n;
    float rough,alpha;
    bool foliage;
    if(!unpackGbufNormal(gTextures[pc.gbuf>>16].Load(int3(px,0)),n,rough,foliage,alpha))return (DiffuseSH)0;
    float error=max(abs(dot(pos-p.position,n)),abs(dot(pos-p.position,p.normal)))/p.depth;
    // Exact equivalence to `exp2(-10000 * error^2) <= 0.01`: `error^2 >= log2(100) / 10000`.
    if(lane!=36 && error*error>=6.64385619e-4)return (DiffuseSH)0;
    uint shading;
    float3 color;
    float metal;
    unpackGbufAlbedo(gTextures[pc.gbuf&65535u].Load(int3(px,0)),color,shading,metal);
    if(shading==SHADING_EMITTER || !any(color>0) || metal>=1.0)return (DiffuseSH)0;
    uint key=surfaceKey(cam,px);
    GpuMaterial m=surfaceMaterial(cam,key&1023u);
    Lobes l=lobes(m,0);
    if(l.transmission>=1.0)return (DiffuseSH)0;
    Surface s=(Surface)0;
    s.p=pos;
    s.n=n;
    s.shading=shading;
    float4 motion=gTextures[pc.motion].Load(int3(px,0));
    GatherHistory old=reprojectGather(cam,px,s,motion,historyLighting(cam,s.p));
    young=uint(!old.valid || old.state.frames<4);
    if(shading==SHADING_FOLIAGE) {
        // No preferred hemisphere for thin two-sided leaves. This is the
        // isotropic component of the normalized three-band projection.
        DiffuseSH sphere=(DiffuseSH)0;
        sphere.first.w=1;
        sphere.diagonal=1./3.;
        return sphere;
    }
    return projectDiffuse(n,1);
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
