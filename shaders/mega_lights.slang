#include "sampling/dispatch_queue.slang"

uint tileIndex(uint2 size,uint2 px) {
    return px.x/8+(px.y/8)*((size.x+7)/8);
}
float2 emitterUV(GpuCamera cam,uint2 cell,uint slot,uint key) {
    uint2 offset=uint2(slot&1,slot>>1);
    uint2 rank=blueRanks(pc.noise,cell*2+offset).zw;
    uint seed=mixBits(key);
    rank^=uint2(seed,seed>>8)&255u;
    return shiftedRanks(rank,cam.screen_and_counts.w);
}

LightCell generateCell(GpuCamera cam,DirectReceiver s,uint2 px,uint2 coord) {
    uint2 size=cam.screen_and_counts.xy;
    float4 motion=gTextures[pc.motion].Load(int3(px,0));
    LightCell c=(LightCell)0;
    c.p=s.p;
    c.normal=packDirection16(s.n);
    uint* grid=(uint*)pc.light_grid_bda;
    GpuLight* lights=(GpuLight*)cam.primaryLights;
    uint n=min(grid[s.offset],LG_MAX_LIGHTS);
    uint mask=0;
    uint costly=0;
    bool compact=n<=32;
    if(compact) {
        [loop]for(uint i=0;i<n;i++) {
            GpuLight l=lights[localLightIndex(grid,s.offset,i)];
            if(analyticOnly(l)) { c.flags|=CELL_ANALYTIC; continue; }
            if(!reaches(l,s))continue;
            mask|=1u<<i;
        }
        costly=countbits(mask);
    } else {
        costly=n;
    }
    if(costly==0)return c;
    uint budget=lightBudget();
    VisibilityGuide prior=(VisibilityGuide)0;
    if(costly>budget) {
        c.flags|=CELL_DENSE;
        float2 uv=(float2(px)+0.5)/size;
        if((pc.flags&4u)!=0) {
            c.receiver=receiverKey(cam,s.p,s.n,localRevision(cam,s.p));
            prior=readGuide(cam,pc.previousGuide,uv,motion,c.receiver);
            if(pc.worldGuide!=0)
                prior=lookupWorldGuide(cam,pc.worldGuide,c.receiver,prior);
        }
    }
    float2 u=blueSample(pc.noise,coord,cam.screen_and_counts.w);
    uint jitter=mixBits(coord.x^(coord.y*0x957ae1c5u)^mixBits(cam.screen_and_counts.w));
    u+=(float2(uint2(jitter,jitter>>16)&65535u)+0.5-32768.0)/16777216.0;
    LightProposal stream=initProposal(u.x,budget);
    [loop]for(uint j=0;j<costly;j++) {
        uint i=compact?uint(firstbitlow(mask)):j;
        mask&=mask-1;
        uint id=localLightIndex(grid,s.offset,i);
        GpuLight l=lights[id];
        if(!compact) {
            if(analyticOnly(l)) { c.flags|=CELL_ANALYTIC; continue; }
            if(!reaches(l,s))continue;
        }
        // A short list is already exact. No need to run LTC / GGX twice.
        float m=costly>budget?logImportance(combined(localResponse(l,s))):1;
        float guiding=castsLocalShadow(l)?guideWeight(prior,lightKey(l)):1;
        if(pc.stageOutput!=0 && m>0)
            c.support+=mixBits((id+1)*0x9e3779b9u^lightKey(l));
        offerLight(stream,id,m,guiding);
    }
    c.lights=finishLights(stream,u.y);
    c.flags|=min(stream.count,budget);
    if(stream.count>budget) {
        c.flags|=CELL_RANDOM|CELL_NOISY;
        if(pc.stageOutput!=0) {
            c.anchor=anchorSlot(stream,u.y);
            if(c.anchor!=0)c.support^=mixBits(stream.strongest+1);
        }
    }
    return c;
}

// Duplicate hard rays can share a test. Area samples retain their UV.
void traceCell(GpuCamera cam,uint64_t vis,uint2 px,uint2 coord,inout LightCell c) {
    VisibilityGuide votes=(VisibilityGuide)0;
    float3 n=unpackDirection16(c.normal);
    uint count=c.flags&CELL_COUNT;
    uint queries=0;
    [loop]for(uint k=0;k<count;k++) {
        uint id=c.lights.id[k];
        GpuLight l=((GpuLight*)cam.primaryLights)[id];
        if(!castsLocalShadow(l))continue;
        bool area=l.shape_params.x>0;
        if(area)c.flags|=CELL_NOISY;
        uint key=lightKey(l);
        uint previous=k;
        if(!area) {
            [unroll]for(uint j=0;j<3;j++)
                if(j<k && c.lights.id[j]==id)previous=j;
        }
        bool visible;
        if(previous<k)visible=c.lights.weight[previous]>0;
        else {
            float2 uv=emitterUV(cam,coord,k,key);
            visible=localVisibility(cam,pc.tlas,pc.cutouts,vis,true,l,c.p,n,uv)>0;
            queries++;
        }
        if(!visible)c.lights.weight[k]=-c.lights.weight[k];
        if((c.flags&CELL_DENSE)!=0)observeLight(votes,key,visible);
    }
    if((c.flags&CELL_DENSE)!=0 && pc.nextGuide!=0) {
        publishGuide(pc.nextGuide,tileIndex(cam.screen_and_counts.xy,px),votes,c.receiver);
        if(pc.worldGuide!=0)stageWorldGuide(cam,pc.worldGuide,c.receiver,votes);
    }
    accumulateCounter(viewFeedback(cam),FB_MEGA_QUERIES,queries);
}

// Reconstruct the same representative on every lane of a footprint.
// Only the representative and rejected neighbors may append a packet.
// Each pixel writes exactly one map entry, even on odd viewport edges.
struct Footprint {
    float3 p;
    uint normal,grid,signature,owner;
};
groupshared Footprint representatives[16];
groupshared uint owners[64];

uint cellSignature(GpuCamera cam,uint2 px,float rough) {
    float tag=gTextures[pc.motion].Load(int3(px,0)).w;
    return (surfaceKey(cam,px)&1023u)|(uint(tag)<<10u)|(uint(round(rough*255))<<24u);
}
bool supportedCell(DirectReceiver s,uint signature,Footprint c) {
    if(c.grid!=s.offset)return false;
    if(((signature^c.signature)&0x00ffffffu)!=0 ||
       abs(float(c.signature>>24)/255-s.rough)>0.06)return false;
    float3 delta=s.p-c.p,n=unpackDirection16(c.normal);
    float tolerance=max(0.008,0.001*length(s.p));
    float limit=lerp(0.9995,0.97,smoothstep(0.15,0.6,s.rough));
    return dot(n,s.n)>limit && max(abs(dot(n,delta)),abs(dot(s.n,delta)))<tolerance &&
           dot(delta,delta)<max(0.0004,0.0004*dot(s.p,s.p));
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_generate(uint3 tid:SV_DispatchThreadID,uint lane:SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy;
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    uint2 px=tid.xy;
    uint pixel=px.x+size.x*px.y;
    bool inside=all(px<size);
    DirectReceiver s=(DirectReceiver)0;
    bool valid=false;
    if(inside)valid=loadReceiver(cam,vis,px,s) && s.shading!=SHADING_EMITTER;
    bool lit=false;
    if(valid)lit=((uint*)pc.light_grid_bda)[s.offset]!=0;
    uint owner=lane;
    uint source=lane;
    bool repair=false;
    if(sampleStride()==2) {
        uint2 block=px/2;
        uint2 q=uint2(shiftedRanks(blueRanks(pc.noise,block).zw,cam.screen_and_counts.w)*2);
        uint2 chosen=min(2*block+q,size-1);
        owner=(chosen.x&7u)+8*(chosen.y&7u);
        uint local=(block.x&3u)+4*(block.y&3u);
        uint signature=0;
        if(lit)signature=cellSignature(cam,px,s.rough);
        if(inside && owner==lane) {
            Footprint f={s.p,packDirection16(s.n),lit?s.offset:~0u,signature,lane};
            representatives[local]=f;
        }
        GroupMemoryBarrierWithGroupSync();
        if(lit) {
            // A full-rate pixel lies 1/4 of a low-res texel from its
            // nearest center on each axis. Stochastically select a tap,
            // clamping at tile borders and rejecting foreign receivers.
            float2 u=shiftedRanks(blueRanks(pc.noise,px+uint2(11,23)).zw,cam.screen_and_counts.w+73);
            int2 side=int2(px&1u)*2-1;
            int2 base=int2(block&3u);
            int2 last=min(int2((size-1)/2)-int2(block)+base,3);
            int2 alternate=clamp(base+side,0,last);
            uint first=uint(u.x<0.25)+2*uint(u.y<0.25);
            repair=true;
            [loop]for(uint k=0;k<4;k++) {
                uint tapIndex=k^first;
                int2 pos=select((uint2(1,2)&tapIndex)!=0,alternate,base);
                Footprint tap=representatives[pos.x+pos.y*4];
                if(tap.owner==lane || supportedCell(s,signature,tap)) {
                    repair=false;
                    source=tap.owner;
                    break;
                }
            }
        }
    }
    uint index=NO_LIGHTS;
    if(lit && (owner==lane || repair)) {
        uint2 coord=repair?px:px/sampleStride();
        LightCell c=generateCell(cam,s,px,coord);
        if((c.flags&CELL_COUNT)!=0) {
            if(repair)c.flags|=CELL_REPAIR;
            index=appendJob64((uint*)pc.work);
            lightPackets(pc.packets,size)[index]=encodePacket(c,pixel);
            if(pc.stageOutput!=0 && (c.flags&CELL_RANDOM)!=0)
                ((uint*)pc.stageOutput)[index]=c.support;
        } else if((c.flags&CELL_ANALYTIC)!=0)index=ANALYTIC_ONLY;
    }
    if(sampleStride()==2) {
        owners[lane]=index;
        GroupMemoryBarrierWithGroupSync();
        if(lit && !repair)index=owners[source];
    }
    if(inside)((uint*)pc.packets)[pixel]=index;
    uint64_t fb=viewFeedback(cam);
    accumulateCounter(fb,FB_MEGA_CELLS,uint(valid && owner==lane));
    accumulateCounter(fb,FB_MEGA_REPAIR,uint(repair));
    accumulateCounter(fb,FB_MEGA_SUPPORTED,uint(lit && !repair));
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_visibility(uint3 tid:SV_DispatchThreadID) {
    uint index=linearThread64(tid);
    if(index>=((uint*)pc.work)[3])return;
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy;
    LightPacket* packets=lightPackets(pc.packets,size);
    LightPacket a=packets[index];
    LightCell c=decodePacket(a);
    uint2 px=uint2(a.pixel%size.x,a.pixel/size.x);
    uint2 coord=(c.flags&CELL_REPAIR)!=0?px:px/sampleStride();
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    traceCell(cam,vis,px,coord,c);
    packets[index].ids.x=a.ids.x|(c.flags<<24);
    packets[index].weight=c.lights.weight;
}

// Evaluate the material at the actual output pixel. Sharing a light ID
// and its visibility never copies a neighboring pixel's BRDF or color.
struct LocalLighting {
    LightResponse exact,noisy;
    float confidence;
    float2 possible;
    bool sampled,randomSelection;
};
void accumulateLocal(inout LocalLighting sum,GpuCamera cam,DirectReceiver s,
                     GpuLight lamp,float weight,bool sampled) {
    // A visibility-only estimate needs the unoccluded response even
    // for a blocked sample. Joint reconstruction does not use this bound.
    bool measure=sampled && !sum.randomSelection && pc.stageOutput!=0;
    if(weight<=0 && !measure)return;
    LightResponse v=localResponse(lamp,s);
    float3 d=localLightVector(lamp,uint(lamp.dir_and_type.w+0.5),s.p);
    float beam=localBeamVisibility(cam,s.p,d);
    if(measure)sum.possible+=beam*float2(lightLuma(v.diffuse),lightLuma(v.specular));
    weight=max(weight,0)*beam;
    if(sampled) {
        sum.noisy.diffuse+=weight*v.diffuse;
        sum.noisy.specular+=weight*v.specular;
    }else {
        sum.exact.diffuse+=weight*v.diffuse;
        sum.exact.specular+=weight*v.specular;
    }
}

LocalLighting shadeLocal(GpuCamera cam,uint64_t vis,DirectReceiver s,uint2 px) {
    uint2 size=cam.screen_and_counts.xy;
    uint* grid=(uint*)pc.light_grid_bda;
    uint n=min(grid[s.offset],LG_MAX_LIGHTS);
    GpuLight* lights=(GpuLight*)cam.primaryLights;
    LocalLighting sum=(LocalLighting)0;
    LightCell c=(LightCell)0;
    bool mega=pc.packets!=0;
    if(mega && n>0) {
        uint index=((uint*)pc.packets)[px.x+size.x*px.y];
        if(index<ANALYTIC_ONLY)c=decodePacket(lightPackets(pc.packets,size)[index]);
        else if(index==ANALYTIC_ONLY)c.flags=CELL_ANALYTIC;
        uint count=c.flags&CELL_COUNT;
        bool random=(c.flags&CELL_RANDOM)!=0;
        sum.sampled=(c.flags&CELL_NOISY)!=0;
        sum.randomSelection=random;
        [loop]for(uint k=0;k<count;k++) {
            float w=c.lights.weight[k];
            if(random)sum.confidence+=rcp(float(count*count)*max(abs(w),1e-6));
            if(w<=0 && (random || pc.stageOutput==0))continue;
            GpuLight l=lights[c.lights.id[k]];
            bool noisy=random || (castsLocalShadow(l) && l.shape_params.x>0);
            accumulateLocal(sum,cam,s,l,w,noisy);
        }
    }
    if(!mega || (c.flags&CELL_ANALYTIC)!=0) {
        [loop]for(uint i=0;i<n;i++) {
            uint id=localLightIndex(grid,s.offset,i);
            GpuLight l=lights[id];
            if((mega && !analyticOnly(l)) || !reaches(l,s))continue;
            bool shadow=castsLocalShadow(l);
            bool noisy=shadow && l.shape_params.x>0;
            float w=1;
            if(shadow) {
                float2 uv=emitterUV(cam,px,i&3u,lightKey(l));
                w=localVisibility(cam,pc.tlas,pc.cutouts,vis,true,l,s.p,s.n,uv);
            }
            sum.sampled=sum.sampled||noisy;
            accumulateLocal(sum,cam,s,l,w,noisy);
        }
    }
    if(all(px==min((px/8)*8+4,size-1))) {
        uint* fb=(uint*)viewFeedback(cam);
        InterlockedAdd(fb[FB_LIGHT_TILES],1u);
        InterlockedAdd(fb[FB_LIGHT_CANDIDATES],n);
        if((c.flags&CELL_DENSE)!=0)InterlockedAdd(fb[FB_LIGHT_FILTERED],1u);
        if((c.flags&CELL_RANDOM)!=0)InterlockedAdd(fb[FB_LIGHT_STOCHASTIC],1u);
    }
    return sum;
}
