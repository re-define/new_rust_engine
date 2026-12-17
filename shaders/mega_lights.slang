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
    return estimate*exposure*0.18>=MEGA_QUALITY.minSampleWeight;
}

struct LightHistory {
    uint previousIndex;
    float powerRatio;
};
SelectedLights propose(GpuCamera cam,DirectReceiver s,uint2 px,uint2 cell,uint n) {
    uint frame=cam.screen_and_counts.w;
    uint budget=lightBudget();
    float2 jitter=blueSample(pc.noise,cell,frame);
    float4 motion=gTextures[pc.motion].Load(int3(px,0));
    float2 previous=motion.z>0?previousPixel(cam,float2(px),motion):float2(px);
    VisibilityGuide guide;
    bool guided=readGuide(cam,pc.visibilityHash,previous,jitter,guide);
    bool valid=guided && anyDirectHistory(cam,pc.previousColors,sampleStride(),previous,motion,dot(s.v,s.n),s.p);
    float exposure=lightingExposure(cam,pc.exposure,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    uint* grid=(uint*)pc.light_grid_bda;
    GpuLight* lights=(GpuLight*)cam.primaryLights;
    LightHistory* history=(LightHistory*)(lights+cam.screen_and_counts.z);
    float u=blueScalar(pc.noise,cell,frame);
    StratifiedCdf4 stream=stratifiedCdf4(u,budget);
    [loop]for(uint i=0;i<n;i++) {
        uint id=localLightIndex(grid,s.offset,i);
        GpuLight l=lights[id];
        if(!lightInRange(l,s,exposure))continue;
        LightResponse response=localResponse(l,s);
        float y=lightLuma(combined(response))*exposure;
        if(y<=MEGA_QUALITY.minSampleWeight)continue;
        // The tile is in last frame's index space. Match entity + generation
        // on the CPU before using the previous slot and power estimate.
        LightHistory old=history[id];
        bool known=guided && old.previousIndex!=0xffffffffu;
        bool visible=!known || wasVisible(guide,old.previousIndex) || y*old.powerRatio<MEGA_QUALITY.minSampleWeight;
        bool penumbra=!known || !valid || (visible && wasHidden(guide,old.previousIndex));
        bool transmission=s.layers.transmission>0 || s.layers.subsurface>0;
        bool independent=castsLocalShadow(l) && anyArea(l) && (penumbra || transmission);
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
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy,extent=cellExtent(size);
    if(any(tid.xy>=extent))return;
    uint index=tid.x+extent.x*tid.y;
    uint2 px=samplePixel(tid.xy,size,cam.screen_and_counts.w);
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    DirectReceiver s;
    bool valid=loadReceiver(cam,vis,px,s) && s.shading!=SHADING_EMITTER;
    LightPacket packet=(LightPacket)0;
    if(valid) {
        uint n=min(((uint*)pc.light_grid_bda)[s.offset],LG_MAX_LIGHTS);
        SelectedLights selected=(SelectedLights)0;
        if(n>0)selected=propose(cam,s,px,tid.xy,n);
        packet=encodePacket(s.p,s.n,selected);
        if(any(selected.weight>0)) {
            uint* queue=(uint*)pc.work;
            uint slot=appendJob64(queue);
            queue[4+slot]=index;
        }
    }
    ((LightPacket*)pc.packets)[index]=packet;
    accumulateCounter(viewFeedback(cam),FB_MEGA_CELLS,uint(valid));
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_visibility(uint3 tid:SV_DispatchThreadID) {
    uint slot=linearThread64(tid);
    uint* queue=(uint*)pc.work;
    if(slot>=queue[3])return;
    uint index=queue[4+slot];
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy,extent=cellExtent(size);
    uint2 cell=uint2(index%extent.x,index/extent.x);
    uint2 px=samplePixel(cell,size,cam.screen_and_counts.w);
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    LightPacket* packets=(LightPacket*)pc.packets;
    LightPacket p=packets[index];
    SelectedLights selected=decodePacket(p);
    float3 normal=unpackDirection16(p.normal);
    VisibilityGuide votes=(VisibilityGuide)0;
    uint queries=0;
    [loop]for(uint j=0;j<lightBudget();j++) {
        if(selected.weight[j]==0)continue;
        uint id=selected.sample[j]&LIGHT_INDEX_MASK;
        GpuLight light=((GpuLight*)cam.primaryLights)[id];
        bool visible=true;
        if(castsLocalShadow(light)) {
            float2 uv=emitterUV(cell,j,cam.screen_and_counts.w);
            visible=localVisibility(cam,pc.tlas,pc.cutouts,vis,true,light,p.p,normal,uv)>0;
            queries++;
        }
        if(!visible)selected.weight[j]=-selected.weight[j];
        observeLight(votes,id,visible);
    }
    packets[index].weight=selected.weight;
    publishGuide(pc.visibilityHash,guideTile(size,px),votes);
    accumulateCounter(viewFeedback(cam),FB_MEGA_QUERIES,queries);
}

// Pick one of the four jittered footprints, including footprints on the
// neighbouring work group. Never fill a depth discontinuity with a forced ray.
bool sampleFootprint(GpuCamera cam,DirectReceiver s,uint2 px,out SelectedLights selected) {
    LightPacket* packets=(LightPacket*)pc.packets;
    uint2 size=cam.screen_and_counts.xy;
    if(sampleStride()==1) {
        selected=decodePacket(packets[px.x+size.x*px.y]);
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
        uint index=q.x+q.y*extent.x;
        indices[i]=index;
        LightPacket tap=packets[index];
        if(!any(tap.p!=0))continue;
        float2 offset=float2(lightRepresentative(uint2(q),size,cam.screen_and_counts.w))-float2(px);
        float error=dot(tap.p-s.p,s.n)/depth;
        weights[i]=upsampleWeight(offset,error,dot(s.n,unpackDirection16(tap.normal)));
    }
    float total=dot(weights,1.);
    selected=(SelectedLights)0;
    if(total<1.e-4)return false;
    if(total<0.01 && pc.directSamples!=0 && pc.previousColors!=0) {
        // A weak fallback is useful on disocclusion. Prefer valid history otherwise.
        float4 m=gTextures[pc.motion].Load(int3(px,0));
        float2 prev=previousPixel(cam,float2(px),m);
        if(anyDirectHistory(cam,pc.previousColors,2,prev,m,dot(s.n,s.v),s.p))return false;
    }
    float u=blueScalar(pc.noise,px,cam.screen_and_counts.w);
    uint idx=indices[selectBilinear(weights,u)];
    selected=decodePacket(packets[idx]);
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
float beamWeight(GpuCamera cam,DirectReceiver s,GpuLight l) {
    float3 d=localLightVector(l,uint(l.dir_and_type.w+0.5),s.p);
    return localBeamVisibility(cam,s.p,d);
}

void resolveSelected(GpuCamera cam,DirectReceiver s,SelectedLights selected,inout LocalLighting sum) {
    uint budget=lightBudget();
    if(!any(selected.weight!=0)) { sum.confidence=1; return; }
    float exposure=lightingExposure(cam,pc.exposure,(cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0);
    uint pending=(1u<<budget)-1u;
    [loop]while(pending!=0) {
        uint lead=uint(firstbitlow(pending));
        uint id=selected.sample[lead]&LIGHT_INDEX_MASK;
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
            GpuLight l=((GpuLight*)cam.primaryLights)[id];
            LightResponse value=localResponse(l,s);
            float mask=MEGA_QUALITY.falloff(lightLuma(combined(value))*exposure);
            addResponse(sum.noisy,value,mask*beamWeight(cam,s,l)*weight/float(budget));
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
        SelectedLights selected;
        sum.sampled=true;
        sum.supported=sampleFootprint(cam,s,px,selected);
        if(sum.supported)resolveSelected(cam,s,selected,sum);
        accumulateCounter(viewFeedback(cam),FB_MEGA_UNSUPPORTED,uint(!sum.supported));
        accumulateCounter(viewFeedback(cam),FB_MEGA_SUPPORTED,uint(sum.supported));
    } else if(pc.packets==0) {
        // Exhaustive reference, independent of the proposal PDF.
        [loop]for(uint i=0;i<n;i++) {
            uint id=localLightIndex(grid,s.offset,i);
            GpuLight l=((GpuLight*)cam.primaryLights)[id];
            if(!reaches(l,s))continue;
            bool shadow=castsLocalShadow(l);
            bool noisy=shadow && anyArea(l);
            float2 uv=emitterUV(px,i&3u,cam.screen_and_counts.w);
            float w=localVisibility(cam,pc.tlas,pc.cutouts,vis,shadow,l,s.p,s.n,uv);
            sum.sampled=sum.sampled || noisy;
            if(w<=0)continue;
            LightResponse v=localResponse(l,s);
            if(noisy)addResponse(sum.noisy,v,beamWeight(cam,s,l)*w);
            else addResponse(sum.exact,v,beamWeight(cam,s,l)*w);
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
