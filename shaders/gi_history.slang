// The filtered atlas is a proposal for the next frame. Four neighboring
// uniform probes share the same world-space chart; compare to the receiver
// plane instead of treating a hash of lighting as a visibility test.
ProbeHistory probeHistory(GpuCamera cam,Probe p,uint2 grid) {
    ProbeHistory h=(ProbeHistory)0;
    uint2 px=seedPixel(p,cam.screen_and_counts.x);
    float4 m=gTextures[pc.motion].Load(int3(px,0));
    h.speed=worldStep(cam,p.position,px,m);
    if(pc.historySrc==0 || m.z<=0 || !validSignal(cam,(uint*)pc.historySrc,traceMode(cam)))return h;
    float2 prev=previousPixel(cam,float2(px),m);
    if(!all(prev>=0) || !all(prev<cam.screen_and_counts.xy))return h;
    float2 anchor=float2(probeJitter(cam.screen_and_counts.w-1));
    int2 base=int2(floor((prev-anchor)/PROBE_SPACING));
    DirectionTile* previous=directionTiles(pc.historySrc);
    [unroll]for(uint k=0;k<4;k++) {
        int2 q=clamp(base+int2(quadrant(k)),0,int2(grid)-1);
        uint slot=q.y*grid.x+q.x;
        uint4 g=previous[slot].guide;
        if(g.x==0u)continue;
        float3 d=asfloat(g.yzw)+cam.previousEye.xyz-p.position;
        bool foliage=foliageProbe(p);
        float error=(foliage?length(d):dot(d,p.normal))/p.depth;
        if(exp2((foliage?-2500.:-10000.)*error*error)>0.1) {
            h.weights[k]=1.;
            h.slots[k]=slot;
        }
    }
    return h;
}
float2 directionalPrior(uint bin,ProbeHistory h) {
    float energy=0,weight=0;
    DirectionTile* previous=directionTiles(pc.historySrc);
    [unroll]for(uint k=0;k<4;k++) {
        if(h.weights[k]==0)continue;
        DirectionBin b=previous[h.slots[k]].bins[bin];
        energy+=lightLuma(binValue(b));
        weight+=1;
    }
    return float2(energy/max(weight,1.),weight*.25);
}
