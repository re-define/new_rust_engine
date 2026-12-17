Probe makeSeed(GpuCamera cam,uint2 pixel) {
    Surface s;
    if(!loadSurface(cam,pixel,s) || !any(s.diffuse>0))return (Probe)0;
    float4 motion=gTextures[pc.motion].Load(int3(pixel,0));
    Probe p;
    p.position=float4(s.p,motion.w);
    p.normal=float4(s.n,abs(mul(cam.view,float4(s.p,1)).z));
    p.radiance=asfloat(uint4(pixel.y*cam.screen_and_counts.x+pixel.x,0,uint(s.shading==SHADING_FOLIAGE),s.revision));
    return p;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_place(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    if(any(id.xy>=grid))return;
    uint index=id.y*grid.x+id.x;
    if(index==0) {
        *(uint4*)pc.work=uint4(0,1,1,0);
        *(uint4*)pc.scratch=uint4(0,1,1,0);
    }
    uint2 origin=id.xy*PROBE_SPACING;
    uint2 extent=min(size-origin,PROBE_SPACING);
    // Keep the spatial phase stable while the directional phase advances.
    // A center-biased jitter breaks up alignment with railings and grates.
    uint2 ranks=fixedRanks(pc.noise,id.xy);
    uint2 center=uint2((0.375+float2(ranks)/1024.0)*extent);
    Probe main=makeSeed(cam,origin+center);
    if(main.normal.w<=0) {
        [loop]for(uint i=0;i<4;i++) {
            uint2 pixel=origin+((quadrant(i+ranks.x)*2u+1u)*extent)/4u;
            main=makeSeed(cam,pixel);
            if(main.normal.w>0)break;
        }
    }
    ((Probe*)pc.probes)[index]=main;
}

float uniformCoverage(GpuCamera cam,Probe test,uint2 pixel,uint2 grid) {
    // Match the two reconstruction passes in resolve. An incompatible
    // object tag need not imply a hole when planes agree at the edge.
    int2 cell=int2(pixel/PROBE_SPACING);
    float width=probeWidth(cam,test.normal.w);
    float2 support=0;
    [loop]for(uint k=0;k<9;k++) {
        int2 q=cell+int2(k%3,k/3)-1;
        if(any(q<0) || any(q>=int2(grid)))continue;
        Probe p=((Probe*)pc.probes)[q.y*grid.x+q.x];
        if(p.normal.w<=0)continue;
        float2 delta=(float2(seedPixel(p,cam.screen_and_counts.x))-float2(pixel))/PROBE_SPACING;
        float w=screenSupport(delta);
        support.x+=w*seedSupport(test,p,width);
        support.y+=w*probeFallback(test.position.xyz,test.normal.xyz,test.normal.w,width,p);
    }
    return max(support.x/PROBE_PRIMARY_MIN,support.y/PROBE_FALLBACK_MIN);
}

// Sixteen lanes examine a stratified footprint per tile. Prefer coherent
// uncovered surfaces over isolated outliers. Keep a second independent
// candidate so two depth layers can compete for the shared block budget.
groupshared Probe candidates[64];
groupshared uint priorities[64];

uint bestCandidate(uint start) {
    uint key=0;
    [unroll]for(uint i=0;i<16;i++)key=max(key,priorities[start+i]);
    return key;
}
[shader("compute")]
[numthreads(8,8,1)]
void cs_mark(uint3 group:SV_GroupID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    uint2 xy=group.xy*2+quadrant(lane>>4u);
    uint tile=xy.y*grid.x+xy.x;
    uint start=lane&~15u;
    uint sub=lane&15u;
    Probe test=(Probe)0;
    if(all(xy<grid)) {
        uint2 origin=xy*PROBE_SPACING;
        uint2 extent=min(size-origin,PROBE_SPACING);
        uint seed=mixBits(tile*16+sub);
        uint2 offset=4*uint2(sub&3,sub>>2)+(uint2(seed,seed>>8)&3u);
        uint2 pixel=origin+(offset*extent)/16u;
        test=makeSeed(cam,pixel);
        if(test.normal.w>0) {
            float coverage=uniformCoverage(cam,test,pixel,grid);
            if(coverage<=1)test.radiance.y=1-0.5*coverage;
        }
    }
    candidates[lane]=test;
    GroupMemoryBarrierWithGroupSync();
    float width=probeWidth(cam,test.normal.w);
    float score=test.radiance.y;
    if(score>0) {
        [loop]for(uint i=0;i<16;i++) {
            Probe other=candidates[start+i];
            if(other.radiance.y<=0 || i==sub)continue;
            score+=0.25*other.radiance.y*seedSupport(test,other,width);
        }
    }
    uint priority=score>0 ? (asuint(score)&~15u)|sub : 0u;
    priorities[lane]=priority;
    GroupMemoryBarrierWithGroupSync();
    uint winner=bestCandidate(start);
    Probe best=candidates[start+(winner&15u)];
    if(priority!=0 && seedSupport(test,best,width)>0.50)priority=0;
    GroupMemoryBarrierWithGroupSync();
    priorities[lane]=priority;
    GroupMemoryBarrierWithGroupSync();
    if(sub>=2 || any(xy>=grid))return;
    if(sub!=0)winner=bestCandidate(start);
    Probe p=(Probe)0;
    if(winner!=0) {
        p=candidates[start+(winner&15u)];
        p.radiance.y=asfloat(winner&~15u);
        incrementCounter(viewFeedback(cam),FB_GI_DEMAND);
    }
    ((Probe*)pc.scratch)[tile*2+sub]=p;
}

groupshared uint blockKeys[128];
groupshared uint allocations[128];
[shader("compute")]
[numthreads(8,8,2)]
void cs_spawn(uint3 id:SV_DispatchThreadID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    bool inside=all(id.xy<grid);
    uint tile=id.y*grid.x+id.x;
    uint candidate=2*tile+id.z;
    Probe p=(Probe)0;
    if(inside)p=((Probe*)pc.scratch)[candidate];
    if(p.normal.w>0) {
        float2 xy=float2(seedPixel(p,size.x));
        float width=probeWidth(cam,p.normal.w);
        [loop]for(int j=0;j<18;j++) {
            int2 q=int2(id.xy)+int2((j/2)%3,j/6)-1;
            if(j/2==4 || any(q<0) || any(q>=int2(grid)))continue;
            uint other=2*(q.y*grid.x+q.x)+(j&1);
            Probe n=((Probe*)pc.scratch)[other];
            if(n.radiance.y<p.radiance.y ||
               (n.radiance.y==p.radiance.y && other>candidate))continue;
            float2 delta=(xy-float2(seedPixel(n,size.x)))/PROBE_SPACING;
            if(redundantSeed(p,n,width,delta)) {
                incrementCounter(viewFeedback(cam),FB_GI_REDUNDANT);
                p=(Probe)0;
                break;
            }
        }
    }
    // Inactive candidates still have unique ranks and clear every unused
    // destination. No atomic allocation order or stale indices enter history.
    uint key=(asuint(p.radiance.y)&~127u)|(127u-lane);
    blockKeys[lane]=key;
    GroupMemoryBarrierWithGroupSync();
    uint rank=0;
    [unroll]for(uint i=0;i<128;i++)rank+=uint(blockKeys[i]>key);
    uint2 allocation=adaptiveBlock(id.xy&~7u,grid);
    uint slot=allocation.x+rank;
    if(rank<allocation.y)((Probe*)pc.probes)[slot]=p;
    else if(p.normal.w>0)incrementCounter(viewFeedback(cam),FB_GI_NO_SLOT);
    allocations[lane]=rank<allocation.y && p.normal.w>0 ? slot : INVALID_PROBE;
    GroupMemoryBarrierWithGroupSync();
    if(inside && id.z==0) {
        uint2 slots=uint2(allocations[lane],allocations[lane+64]);
        adaptiveMap(pc.probes,grid)[tile]=slots;
        if(all(slots!=INVALID_PROBE))incrementCounter(viewFeedback(cam),FB_GI_DUAL_TILE);
    }
}
