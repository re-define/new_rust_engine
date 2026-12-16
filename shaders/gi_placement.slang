uint2 seedPixel(Probe p,uint width) {
    uint i=asuint(p.radiance.x);
    return uint2(i%width,i/width);
}
Probe makeSeed(GpuCamera cam,uint2 pixel) {
    Surface s;
    if(!loadSurface(cam,pixel,s) || !any(s.diffuse>0))return (Probe)0;
    float4 motion=gTextures[pc.motion].Load(int3(pixel,0));
    Probe p;
    p.position=float4(s.p,motion.w);
    p.normal=float4(s.n,abs(mul(cam.view,float4(s.p,1)).z));
    p.radiance=asfloat(uint4(pixel.y*cam.screen_and_counts.x+pixel.x,0,0,s.revision));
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
    uint4 ranks=blueRanks(pc.noise,id.xy);
    uint2 center=uint2((0.375+float2(ranks.zw)/1024.0)*extent);
    Probe main=makeSeed(cam,origin+center);
    if(main.normal.w<=0) {
        [loop]for(uint i=0;i<4;i++) {
            uint2 pixel=origin+((quadrant(i+ranks.x)*2u+1u)*extent)/4u;
            main=makeSeed(cam,pixel);
            if(main.normal.w>0)break;
        }
    }
    ((Probe*)pc.probes)[2*index]=main;
}

float uniformCoverage(GpuCamera cam,Probe test,uint2 pixel,uint2 grid) {
    float2 f=(float2(pixel)+0.5)/PROBE_SPACING-0.5;
    int2 cell=int2(floor(f));
    float width=probeWidth(cam,test.normal.w);
    float total=0,covered=0;
    [unroll]for(uint k=0;k<4;k++) {
        int2 q=cell+int2(quadrant(k));
        if(any(q<0) || any(q>=int2(grid)))continue;
        float2 tent=1-abs(float2(q)-f);
        float w=tent.x*tent.y;
        Probe p=((Probe*)pc.probes)[2*(q.y*grid.x+q.x)];
        covered+=w*seedSupport(test,p,width);
        total+=w;
    }
    return covered/max(total,0.001);
}

// Eight stratified tests span the whole tile, also at partial viewport edges.
[shader("compute")]
[numthreads(8,8,1)]
void cs_mark(uint3 id:SV_DispatchThreadID) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    if(any(id.xy>=grid))return;
    uint index=id.y*grid.x+id.x;
    uint seed=mixBits(index);
    Probe best=(Probe)0;
    float highest=0;
    uint2 origin=id.xy*PROBE_SPACING;
    uint2 extent=min(size-origin,PROBE_SPACING);
    [loop]for(uint i=0;i<8;i++) {
        uint q=(seed+i)&7;
        uint x=q&3,y=(q>>2)*2+((q^(seed>>5))&1u);
        uint2 offset=4*uint2(x,y)+(uint2(seed>>6,seed>>8)&3u);
        uint2 pixel=origin+(offset*extent)/16u;
        Probe test=makeSeed(cam,pixel);
        if(test.normal.w<=0)continue;
        float coverage=uniformCoverage(cam,test,pixel,grid);
        if(coverage>0.50)continue;
        float score=1-coverage;
        if(highest>0 && seedSupport(test,best,probeWidth(cam,test.normal.w))>0.62)
            highest+=0.12;
        else if(score>highest) {best=test; highest=score;}
    }
    if(highest>0)incrementCounter(viewFeedback(cam),FB_GI_DEMAND);
    best.radiance.y=highest;
    ((Probe*)pc.scratch)[index]=best;
}

groupshared float candidateScores[64];
[shader("compute")]
[numthreads(8,8,1)]
void cs_spawn(uint3 id:SV_DispatchThreadID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    uint2 size=cam.screen_and_counts.xy;
    uint2 grid=probeGrid(size);
    bool inside=all(id.xy<grid);
    uint index=id.y*grid.x+id.x;
    Probe p=(Probe)0;
    if(inside)p=((Probe*)pc.scratch)[index];
    if(p.normal.w>0) {
        float2 xy=float2(seedPixel(p,size.x));
        float width=probeWidth(cam,p.normal.w);
        [loop]for(int j=0;j<9;j++) {
            int2 q=int2(id.xy)+int2(j%3,j/3)-1;
            if(j==4 || any(q<0) || any(q>=int2(grid)))continue;
            uint other=q.y*grid.x+q.x;
            Probe n=((Probe*)pc.scratch)[other];
            if(n.radiance.y<p.radiance.y ||
               (n.radiance.y==p.radiance.y && other>index))continue;
            float2 delta=(xy-float2(seedPixel(n,size.x)))/PROBE_SPACING;
            if(redundantSeed(p,n,width,delta)) {p=(Probe)0; break;}
        }
    }
    // Bound work per 8x8 block, with deterministic priority even when
    // GPU workgroups finish out of order. Never publish a stale slot.
    candidateScores[lane]=p.radiance.y;
    GroupMemoryBarrierWithGroupSync();
    if(!inside)return;
    if(p.normal.w>0) {
        uint2 active=min(grid-(id.xy&~7u),8u);
        uint budget=(active.x*active.y+1u)/2u;
        uint rank=0;
        [unroll]for(uint i=0;i<64;i++) {
            float s=candidateScores[i];
            rank+=uint(s>p.radiance.y || (s==p.radiance.y && i<lane));
        }
        if(rank>=budget)p=(Probe)0;
    }
    ((Probe*)pc.probes)[2*index+1]=p;
}
