// Find up to four previous tiles supporting this receiver. The same
// correspondence guides the next PDF and verifies later measurements.
struct ProbeHistory {
    uint4 slots;
    float4 weights;
    uint lights;
    float motion;
    float confidence;
    uint covered;
};
ProbeHistory probeHistory(GpuCamera cam,Probe p,uint2 grid) {
    ProbeHistory h=(ProbeHistory)0;
    h.lights=historyLighting(cam,p.position.xyz);
    if(pc.history!=2 || pc.historySrc==0)return h;
    if(!validSignal(cam,(uint*)pc.historySrc,traceMode(cam)))return h;
    uint2 size=cam.screen_and_counts.xy;
    uint2 px=seedPixel(p,size.x);
    float4 velocity=gTextures[pc.motion].Load(int3(px,0));
    if(velocity.z<=0)return h;
    h.motion=movingReceiver(cam,p.position.xyz,px,velocity)?1:0;
    HistoryPlane plane=previousPlane(cam,velocity,float2(px),p.normal.xyz,h.lights);
    if(any(plane.pixel<0) || any(plane.pixel>=float2(size)))return h;
    int2 base=int2(floor((plane.pixel+0.5)/PROBE_SPACING-0.5));
    DirectionTile* previous=directionTiles(pc.historySrc);
    [unroll]for(uint k=0;k<4;k++) {
        int2 q=base+int2(quadrant(k));
        if(any(q<0) || any(q>=int2(grid)))continue;
        uint slot=2*(q.y*grid.x+q.x);
        [unroll]for(uint j=0;j<2;j++) {
            uint4 g=previous[slot+j].guide;
            if(g.x==0u || g.w!=asuint(p.radiance.w))continue;
            int2 tap=int2(g.z%size.x,g.z/size.x);
            float2 d=(float2(tap)-plane.pixel)/PROBE_SPACING;
            float w=compatible(plane,g.xy,tap)*exp2(-2.5*dot(d,d));
            if(w>h.weights[k]) {
                h.weights[k]=w;
                h.slots[k]=slot+j;
            }
        }
    }
    h.confidence=saturate(dot(h.weights,1.0));
    return h;
}

struct BinHistory {
    float4 value;
    float support,age,distance;
};
BinHistory binHistory(uint bin,ProbeHistory h) {
    BinHistory prior=(BinHistory)0;
    if(h.confidence<=0)return prior;
    DirectionTile* previous=directionTiles(pc.historySrc);
    float moving=0;
    [unroll]for(uint k=0;k<4;k++) {
        if(h.weights[k]<=0)continue;
        DirectionBin b=previous[h.slots[k]].bins[bin];
        float2 info=unpackPair(b.support);
        float w=h.weights[k]*saturate(info.x*8);
        if(w<=0)continue;
        prior.value+=binValue(b)*w;
        prior.support+=w;
        prior.age+=abs(info.y)*w;
        prior.distance+=abs(hitDistance(b))*w;
        if(hitDistance(b)<0)moving+=w;
    }
    float inv=1/max(prior.support,0.00001);
    prior.value*=inv;
    prior.age*=inv;
    prior.distance*=inv*(moving>0?-1:1);
    prior.support=saturate(prior.support);
    return prior;
}

// Guide only. A nearest valid directional texel is cheap to query and
// never supplies visibility or energy for the actual first segment.
bool farGuide(GpuCamera cam,float3 p,float3 direction,out float3 value) {
    value=0;
    RcRegion region;
    if(pc.directional==0 || !rcRegion(cam,p,region))return false;
    int3 coord=region.cell+int3(round(region.fraction));
    uint slot=rcIndex(coord,region.level);
    uint physical=rcReady(pc.directional)[slot];
    if(physical==0)return false;
    uint ray=rcDirectionIndex(direction);
    float3 sampleDir;
    RcRay entry=rcSample(rcPage(pc.directional,physical),ray,cam.screen_and_counts.w,sampleDir);
    if(entry.depthKey==65535u)return false;
    if(entry.depthKey==0)return true;
    float3 hit=rcLocation(cam,coord,region.level)+sampleDir*rcDepth(entry);
    if(rcLightTag(cam,hit)!=(entry.depthKey>>16))return false;
    value=unpackRadiance(entry.bounce);
    return true;
}

// A directional change is local. A moving hand in one cone must not
// invalidate every illuminated direction on the static floor underneath it.
DirectionBin temporalBin(GpuCamera cam,uint bin,ProbeHistory h,float4 value,float distance,float area) {
    BinHistory previous=binHistory(bin,h);
    if(previous.support<0.08)return encodeBin(value,distance,area,1);
    uint64_t fb=viewFeedback(cam);
    float nearDepth=min(abs(previous.distance),abs(distance));
    float dz=abs(abs(previous.distance)-abs(distance));
    float agreement=1-smoothstep(0.12,0.65,dz/(0.25+nearDepth));
    if(distance<0 || previous.distance<0 || agreement<=0) {
        countCache(fb,FB_GI_BIN_CHANGE);
        // A negative count identifies a measured disocclusion. A new
        // direction without a comparable prior is simply one sample old.
        return encodeBin(value,distance,area,-1);
    }
    float sigma=sqrt(varianceGI(value)+varianceGI(previous.value));
    float delta=lightLuma(abs(value.rgb-previous.value.rgb));
    float trust=saturate((0.03+1.5*sigma)/max(delta,0.0001));
    float support=saturate(2*previous.support);
    float limit=lerp(8.0,2.0,h.motion);
    float age=1+min(previous.age,limit-1)*trust*support*agreement;
    countCache(fb,FB_GI_BIN_REUSE);
    return encodeBin(lerp(previous.value,value,1.0/age),distance,area,age);
}
