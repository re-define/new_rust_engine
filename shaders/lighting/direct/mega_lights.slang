#include "sampling/dispatch_queue.slang"
#include "sampling/metrics.slang"

uint2 cellExtent(uint2 size) { return (size+sampleStride()-1u)/sampleStride(); }
uint2 samplePixel(uint2 cell,uint2 size,uint frame) {
    return sampleStride()==1?cell:lightRepresentative(cell,size,frame);
}
float2 emitterUV(uint2 cell,uint slot,uint frame) {
    uint2 uv=cell+uint2(NOISE_TILE_SIDE/2u,0);
    return emitterStratum(blueRanks(pc.noise,uv,frame),slot);
}

bool anyArea(GpuLight light) {
    uint kind=uint(light.dir_and_type.w+0.5);
    return light.shape_params.x>0 || (kind==5 && light.shape_params.y>0);
}

// An inexpensive bound rejects sources before evaluating the complete
// split BRDF. Radii and intensities here are in metres and candela.
bool lightInRange(GpuLight light,DirectReceiver s,float exposure) {
    if(!reaches(light,s))return false;
    uint kind=uint(light.dir_and_type.w+0.5);
    float3 d=localLightVector(light,kind,s.p);
    float d2=max(0.01,dot(d,d));
    float power=lightLuma(light.color_and_power.rgb)*light.color_and_power.w;
    if(kind==3u)power*=light.shape_params.x*light.shape_params.y;
    if(kind==4u)power*=3.14159265*light.shape_params.x*light.shape_params.x;
    float estimate=power*lightRangeWindow(d2,light.pos_and_range.w)/(3.14159265*d2);
    float a2=max(s.rough*s.rough,0.01);
    float responseBound=max(max(s.albedo.r,max(s.albedo.g,s.albedo.b)),0.25/a2);
    return estimate*exposure*responseBound>=MEGA_QUALITY.minSampleWeight;
}

struct LightHistory {
    uint previousIndex;
    float powerRatio;
};
SelectedLights propose(GpuCamera cam,DirectReceiver s,uint2 px,uint2 cell,uint n) {
    uint frame=cam.screen_and_counts.w;
    uint budget=lightBudget();
    float2 jitter;
    float u;
    blueSampleAndScalar(pc.noise,cell,frame,jitter,u);
    float4 motion=gTextures[pc.motion].Load(int3(px,0));
    float2 previous=motion.z>0?previousPixel(cam,float2(px),motion):float2(px);
    VisibilityGuide guide;
    bool guided=readGuide(cam,pc.visibilityHash,previous,jitter,guide);
    bool valid=guided && anyDirectHistory(cam,pc.previousColors,sampleStride(),previous,motion,dot(s.v,s.n),s.p,s.n);
    float exposure=lightingExposure(cam,pc.exposure,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    float a2=max(s.rough*s.rough,0.01);
    float responseBound=max(max(s.albedo.r,max(s.albedo.g,s.albedo.b)),0.25/a2);
    float boundScale=exposure*responseBound*(1.0/3.14159265);
    bool clipsHorizon=tubeClipsHorizon(s);
    bool transmission=s.layers.transmission>0 || s.layers.subsurface>0;
    uint* grid=(uint*)pc.light_grid_bda;
    GpuLight* lights=(GpuLight*)cam.primaryLights;
    LightHistory* history=(LightHistory*)(lights+cam.screen_and_counts.z);
    StratifiedCdf4 stream=stratifiedCdf4(u,budget);
    [loop]for(uint i=0;i<n;i++) {
        uint id=localLightIndex(grid,s.offset,i);
        GpuLight l=lights[id];
        uint kind=uint(l.dir_and_type.w+0.5);
        float3 d=localLightVector(l,kind,s.p);
        float d2=dot(d,d);
        float range=max(l.pos_and_range.w,0.1);
        if(d2>range*range)continue;
        if(kind!=3u && kind!=4u && clipsHorizon) {
            if(kind==5u && l.shape_params.y>0.0) {
                float halfLen=0.5*l.shape_params.y;
                float radius=max(l.shape_params.x,0.05);
                if(dot(s.n,l.pos_and_range.xyz-s.p)+halfLen*abs(dot(s.n,normalize(l.dir_and_type.xyz)))<=-radius)continue;
            } else if(dot(s.n,d)<=0.0) {
                continue;
            }
        }
        float d2Clamped=max(0.01,d2);
        float power=lightLuma(l.color_and_power.rgb)*l.color_and_power.w;
        if(kind==3u)power*=l.shape_params.x*l.shape_params.y;
        else if(kind==4u)power*=3.14159265*l.shape_params.x*l.shape_params.x;
        float estimate=power*lightRangeWindow(d2Clamped,l.pos_and_range.w)/d2Clamped;
        if(estimate*boundScale<MEGA_QUALITY.minSampleWeight)continue;

        LightResponse response=localImportanceResponseKnownVec(l,kind,d,d2,s);
        float y=lightLuma(combined(response))*exposure;
        if(y<=MEGA_QUALITY.minSampleWeight)continue;
        // The tile is in last frame's index space. Match entity + generation
        // on the CPU before using the previous slot and power estimate.
        LightHistory old=history[id];
        bool known=guided && old.previousIndex!=0xffffffffu;
        bool visible=!known || wasVisible(guide,old.previousIndex) || y*old.powerRatio<MEGA_QUALITY.minSampleWeight;
        bool penumbra=!known || !valid || (visible && wasHidden(guide,old.previousIndex));
        // Keep shadowed TubeArea slots unmerged so each draw integrates its own stratified point along the strip.
        bool independent=castsLocalShadow(l) && anyArea(l) && (penumbra || transmission || isTubeLight(l));
        uint tag=id|(visible?0u:LIGHT_SUPPRESSED)|(independent?LIGHT_INDEPENDENT:0u);
        appendMass(stream,tag,MEGA_QUALITY.mass(y,visible,valid));
    }
    SelectedLights result=finishLights(stream,budget);
    uint merged=0,hidden=0;
    [unroll]for(uint j=0;j<4;j++) {
        if(j>=budget || result.weight[j]==0)continue;
        hidden+=uint((result.sample[j]&LIGHT_SUPPRESSED)!=0);
        if(j+1<budget && canMerge(result.sample[j],result.sample[min(j+1,3u)])) {
            result.weight[j]=0;
            merged++;
        }
    }
    uint64_t fb=viewFeedback(cam);
    accumulateCounter(fb,FB_MEGA_GUIDED,uint(valid));
    accumulateCounter(fb,FB_MEGA_VISIBLE,stream.total>0?budget-hidden:0u);
    accumulateCounter(fb,FB_MEGA_HIDDEN,hidden);
    accumulateCounter(fb,FB_MEGA_MERGED,merged);
    return result;
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_generate(uint3 tid:SV_DispatchThreadID) {
    if (!hasLocalLights()) return;
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy,extent=cellExtent(size);
    if(any(tid.xy>=extent))return;
    uint index=tid.x+extent.x*tid.y;
    uint2 px=samplePixel(tid.xy,size,cam.screen_and_counts.w);
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    DirectReceiver s;
    bool valid=loadReceiverBase(cam,vis,px,s) && s.shading!=SHADING_EMITTER;
    LightPacket packet=(LightPacket)0;
    uint myJobs[4];
    uint myRays=0u;
    VisibilityGuide nonShadowVotes=(VisibilityGuide)0;
    if(valid) {
        uint n=min(((uint*)pc.light_grid_bda)[s.offset],LG_MAX_LIGHTS);
        SelectedLights selected=(SelectedLights)0;
        if(n>0) {
            s.layers=pixelLobes(cam,px,s.emission);
            selected=propose(cam,s,px,tid.xy,n);
        }
        packet=encodePacket(s.p,s.n,selected,encodePacketMeta(s.rough,tubeClipsHorizon(s)));
        if(any(selected.weight>0)) {
            uint budget=lightBudget();
            GpuLight* lights=(GpuLight*)cam.primaryLights;
            [unroll]for(uint j=0u;j<4u;++j) {
                if(j>=budget || selected.weight[j]==0.0)continue;
                uint id=selected.sample[j]&LIGHT_INDEX_MASK;
                if(castsLocalShadow(lights[id])) {
                    myJobs[myRays++]=(index<<2u)|j;
                } else {
                    observeLight(nonShadowVotes,id,true);
                }
            }
        }
    }
    ((LightPacket*)pc.packets)[index]=packet;
    if(myRays>0u) {
        uint prefix=WavePrefixSum(myRays);
        uint total=WaveActiveSum(myRays);
        uint base=0u;
        if(WaveIsFirstLane())base=reserveJobs64((uint*)pc.work,total);
        uint dst=WaveReadLaneFirst(base)+prefix;
        uint* queue=(uint*)pc.work;
        for(uint k=0u;k<myRays;++k)queue[4u+dst+k]=myJobs[k];
    }
    if(pc.directSamples!=0 && any(nonShadowVotes.visible!=0u)) {
        publishGuide(pc.directSamples,guideTile(size,px),nonShadowVotes);
    }
    accumulateCounter(viewFeedback(cam),FB_MEGA_CELLS,uint(valid));
}

#include "lighting/direct/mega_visibility.slang"

// Pick one of the four jittered footprints, including footprints on the
// neighbouring work group. Never fill a depth discontinuity with a forced ray.
bool sampleFootprint(GpuCamera cam,DirectReceiver s,uint2 px,out LightPacket packet,out uint2 packetCell) {
    LightPacket* packets=(LightPacket*)pc.packets;
    uint2 size=cam.screen_and_counts.xy;
    if(sampleStride()==1) {
        packetCell=px;
        packet=packets[px.x+size.x*px.y];
        return true;
    }
    uint2 extent=cellExtent(size);
    int2 origin=(int2(px)-1)>>1;
    float depth=max(abs(mul(cam.view,float4(s.p,1)).z),1.e-4);
    float4 weights=0;
    uint4 indices=0;
    [unroll]for(uint i=0;i<4;i++) {
        int2 q=origin+int2(i&1u,i>>1u);
        if(any(q<0) || any(q>=int2(extent)))continue;
        uint index=uint(q.x)+uint(q.y)*extent.x;
        indices[i]=index;
        LightPacket tap=packets[index];
        if(!any(tap.p!=0))continue;
        float2 offset=float2(lightRepresentative(uint2(q),size,cam.screen_and_counts.w))-float2(px);
        float error=dot(tap.p-s.p,s.n)/depth;
        weights[i]=upsampleWeight(offset,error,dot(s.n,unpackDirection16(tap.normal)));
    }
    float total=dot(weights,1.);
    packet=(LightPacket)0;
    packetCell=0;
    if(total<1.e-4)return false;
    if(total<0.01 && pc.directSamples!=0 && pc.previousColors!=0) {
        // A weak fallback is useful on disocclusion. Prefer valid history otherwise.
        float4 m=gTextures[pc.motion].Load(int3(px,0));
        float2 prev=previousPixel(cam,float2(px),m);
        if(anyDirectHistory(cam,pc.previousColors,2,prev,m,dot(s.n,s.v),s.p,s.n))return false;
    }
    float u=blueScalar(pc.noise,px,cam.screen_and_counts.w);
    uint idx=indices[selectBilinear(weights,u)];
    packetCell=uint2(idx%extent.x,idx/extent.x);
    packet=packets[idx];
    return true;
}

struct LocalLighting {
    LightResponse exact,noisy;
    float confidence;
    bool sampled,supported;
};
void addResponse(inout LightResponse dst,LightResponse value,float weight) {
    dst.diffuse+=value.diffuse*weight;
    dst.specular+=value.specular*weight;
}

void resolveSelected(GpuCamera cam,DirectReceiver s,LightPacket packet,uint2 packetCell,inout LocalLighting sum) {
    SelectedLights selected=decodePacket(packet);
    uint budget=lightBudget();
    if(!any(selected.weight!=0)) { sum.confidence=1; return; }
    float exposure=lightingExposure(cam,pc.exposure,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    float3 packetNormal=unpackDirection16(packet.normal);
    float packetRough;
    bool packetClip;
    decodePacketMeta(packet,packetRough,packetClip);
    uint pending=(1u<<budget)-1u;
    [loop]while(pending!=0) {
        uint lead=uint(firstbitlow(pending));
        uint id=selected.sample[lead]&LIGHT_INDEX_MASK;
        GpuLight l=((GpuLight*)cam.primaryLights)[id];
        if(isTubeLight(l) && castsLocalShadow(l)) {
            float4 slotWeights=0.0;
            bool anyLit=false;
            uint draws=1;
            [unroll]for(uint j=0;j<4;j++) {
                if(j>=budget || (selected.sample[j]&LIGHT_INDEX_MASK)!=id)continue;
                pending&=~(1u<<j);
                float inversePdf=selected.weight[j];
                if(inversePdf==0) { draws++; continue; }
                if(inversePdf>0) {
                    bool visible=(selected.sample[j]&LIGHT_SUPPRESSED)==0;
                    slotWeights[j]=MEGA_QUALITY.shadingWeight(inversePdf,visible)*float(draws);
                    if(visible)sum.confidence+=float(draws)/inversePdf;
                    anyLit=true;
                }
                draws=1;
            }
            if(anyLit) {
                float weightScale=tubeWeightScale(l,s.p);
                TubeDistribution dist=makeTubeDistribution(l,packet.p,packetNormal,packetRough,packetClip);
                if(weightScale>0.0 && dist.valid) {
                    LightResponse tubeSum=(LightResponse)0;
                    uint2 ranks=blueRanks(pc.noise,packetCell+uint2(NOISE_TILE_SIDE/2u,0),cam.screen_and_counts.w);
                    [unroll]for(uint j=0;j<4;j++) {
                        if(slotWeights[j]<=0.0)continue;
                        float2 uv=emitterStratum(ranks,j);
                        float spineS,pdfS;
                        sampleTubeSpine(dist,uv.y,spineS,pdfS);
                        LightResponse value=evalTubePointBrdf(l,s,dist.axis,dist.radius,weightScale,spineS,pdfS);
                        addResponse(tubeSum,value,slotWeights[j]/float(budget));
                    }
                    float sampleY=lightLuma(combined(tubeSum))*exposure;
                    // Only run the deterministic 4-point threshold fade when luminance is near the culling floor.
                    float mask=(sampleY>MEGA_QUALITY.minSampleWeight*16.0)
                        ?1.0
                        :MEGA_QUALITY.falloff(lightLuma(combined(localImportanceResponse(l,s)))*exposure);
                    addResponse(sum.noisy,tubeSum,mask);
                }
            }
            continue;
        }
        float weight=0;
        uint draws=1;
        [unroll]for(uint j=0;j<4;j++) {
            if(j>=budget || (selected.sample[j]&LIGHT_INDEX_MASK)!=id)continue;
            pending&=~(1u<<j);
            float inversePdf=selected.weight[j];
            if(inversePdf==0) { draws++; continue; }
            if(inversePdf>0) {
                bool visible=(selected.sample[j]&LIGHT_SUPPRESSED)==0;
                weight+=MEGA_QUALITY.shadingWeight(inversePdf,visible)*draws;
                if(visible)sum.confidence+=float(draws)/inversePdf;
            }
            draws=1;
        }
        if(weight>0) {
            LightResponse value=localResponse(l,s);
            float mask=MEGA_QUALITY.falloff(lightLuma(combined(value))*exposure);
            addResponse(sum.noisy,value,mask*weight/float(budget));
        }
    }
    sum.confidence/=float(budget);
}

LocalLighting shadeLocal(GpuCamera cam,uint64_t vis,DirectReceiver s,uint2 px) {
    uint2 size=cam.screen_and_counts.xy;
    uint* grid=(uint*)pc.light_grid_bda;
    uint n=min(grid[s.offset],LG_MAX_LIGHTS);
    LocalLighting sum=(LocalLighting)0;
    sum.supported=true;
    if(pc.packets!=0 && n>0) {
        LightPacket packet;
        uint2 packetCell;
        sum.sampled=true;
        sum.supported=sampleFootprint(cam,s,px,packet,packetCell);
        if(sum.supported)resolveSelected(cam,s,packet,packetCell,sum);
        accumulateCounter(viewFeedback(cam),FB_MEGA_UNSUPPORTED,uint(!sum.supported));
        accumulateCounter(viewFeedback(cam),FB_MEGA_SUPPORTED,uint(sum.supported));
    } else if(pc.packets==0) {
        // Exhaustive reference, independent of the proposal PDF.
        [loop]for(uint i=0;i<n;i++) {
            uint id=localLightIndex(grid,s.offset,i);
            GpuLight l=((GpuLight*)cam.primaryLights)[id];
            if(!reaches(l,s))continue;
            bool shadow=castsLocalShadow(l);
            bool filtered=pc.directSamples!=0;
            if(isTubeLight(l)) {
                if(!shadow) {
                    addResponse(sum.exact,evalTubeQuad(l,s,8u),1.0);
                    continue;
                }
                float weightScale=tubeWeightScale(l,s.p);
                TubeDistribution dist=makeTubeDistribution(l,s.p,s.n,s.rough,tubeClipsHorizon(s));
                if(weightScale<=0.0 || !dist.valid)continue;
                // Beyond eight diameters, integrate a tube deterministically with
                // 4 diffuse + 4 specular stratified samples so it stays out of the
                // noisy direct history. Raw captures still take one stochastic sample.
                bool longTube=filtered && l.shape_params.y>16.0*l.shape_params.x;
                bool noisy=!longTube;
                uint count=longTube?8u:(filtered?4u:1u);
                sum.sampled=sum.sampled || noisy;
                float invCount=rcp(float(count));
                [loop]for(uint j=0;j<count;j++) {
                    float t=(float(j)+0.5)/8.0;
                    float2 uv=longTube?float2(frac(3.0*t),t)
                        :emitterUV(px,(lightKey(l)+j)&3u,cam.screen_and_counts.w);
                    TubeSample ts=sampleTube(dist,uv);
                    VisibilityQuery q=tubeVisibilityQuery(ts,dist.radius,s.p,s.n);
                    float visSample=queryVisibility(cam,pc.tlas,pc.cutouts,vis,q);
                    if(visSample<=0.0)continue;
                    LightResponse v=evalTubePointBrdf(l,s,dist.axis,dist.radius,weightScale,ts.s,ts.pdfS);
                    if(noisy)addResponse(sum.noisy,v,visSample*invCount);
                    else addResponse(sum.exact,v,visSample*invCount);
                }
                continue;
            }
            bool noisy=shadow && anyArea(l);
            uint count=filtered && noisy?4u:1u;
            float w=0;
            [loop]for(uint j=0;j<count;j++) {
                float2 uv=emitterUV(px,(lightKey(l)+j)&3u,cam.screen_and_counts.w);
                w+=localVisibility(cam,pc.tlas,pc.cutouts,vis,shadow,l,s.p,s.n,uv);
            }
            w/=count;
            sum.sampled=sum.sampled || noisy;
            if(w<=0)continue;
            LightResponse v=localResponse(l,s);
            if(noisy)addResponse(sum.noisy,v,w);
            else addResponse(sum.exact,v,w);
        }
    }
    if(all(px==min((px/8)*8+4,size-1))) {
        uint* fb=(uint*)viewFeedback(cam);
        InterlockedAdd(fb[FB_LIGHT_TILES],1u);
        InterlockedAdd(fb[FB_LIGHT_CANDIDATES],n);
        if(n>lightBudget())InterlockedAdd(fb[FB_LIGHT_FILTERED],1u);
        if(sum.sampled)InterlockedAdd(fb[FB_LIGHT_STOCHASTIC],1u);
    }
    return sum;
}
