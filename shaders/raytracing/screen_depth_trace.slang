#ifndef SCREEN_DEPTH_TRACE_INCLUDED
#define SCREEN_DEPTH_TRACE_INCLUDED

// World distances are in metres. Traversal itself is linear in pixel XY
// and reverse device depth. A ray parameter in this space is NOT distance.
struct ScreenSegment {
    float distance;     // Candidate surface in world units, if found
    float freeDistance; // Last interval proven clear in the visible layer
    uint2 pixel;
    bool hit;
    bool complete;
};

float screenRayDistance(float fraction,float startW,float endW,float extent) {
    return extent*(fraction*startW)/max(1.e-6,lerp(endW,startW,fraction));
}

uint2 depthLevelSize(uint2 size,uint level) {
    return ((size-1u)>>level)+1u;
}
float visibleDepth(uint64_t vis,uint2 size,uint2 pixel) {
    return asfloat(uint(((uint64_t*)vis)[pixel.y*size.x+pixel.x]>>32));
}
float filteredDepth(uint64_t vis,uint2 size,float2 xy) {
    float2 uv=clamp(xy-0.5,0.,float2(size-1));
    uint2 a=uint2(uv),b=min(a+1,size-1);
    float2 t=frac(uv);
    float top=lerp(visibleDepth(vis,size,a),visibleDepth(vis,size,uint2(b.x,a.y)),t.x);
    float bottom=lerp(visibleDepth(vis,size,uint2(a.x,b.y)),visibleDepth(vis,size,b),t.x);
    return lerp(top,bottom,t.y);
}

// Move just inside the next cell, even when heading toward smaller XY.
// The caller clips iteration to the viewport and does not pad odd sizes.
float exitDepthCell(float2 uv,float edge,float2 signStep,float2 start,float2 inverse) {
    float2 border=(floor(uv/edge)+saturate(signStep))*edge+signStep*0.005;
    float2 t=(border-start)*inverse;
    return min(t.x,t.y);
}

bool certainScreenHit(uint64_t levels,uint2 size,float3 hit,float3 delta,float remaining,uint steps) {
    uint2 halfSize=depthLevelSize(size,1);
    float step=min(remaining/float(steps),2.0/max(length(delta.xy),1.e-5));
    [loop]for(uint i=1;i<steps;i++) {
        float3 q=hit+delta*(step*i);
        if(any(q.xy<0.) || any(q.xy>=size))return false;
        uint2 cell=uint2(q.xy)>>1u;
        if(q.z>((float*)levels)[cell.y*halfSize.x+cell.x])return false;
    }
    return true;
}

// Coarse levels contain the closest surface in each cell. March to the
// next XY boundary only when the whole interval is in front of that bound.
// A possible crossing descends to the visibility buffer, never to a CPU
// geometry proxy. Uncertain and offscreen intervals remain unresolved.
ScreenSegment traceVisibleDepth<let FILTER_DEPTH:bool,let CERTAINTY:uint>(
    GpuCamera cam,uint64_t vis,float3 origin,float3 direction,float extent,float thickness) {
    ScreenSegment result=(ScreenSegment)0;
    uint64_t levels=(*(GpuVisFrameDesc*)cam.vis_frame_bda).nearest_depth_bda;
    if(levels==0 || extent<=0)return result;
    uint2 size=cam.screen_and_counts.xy;
    float4 a=mul(cam.view_proj,float4(origin,1));
    if(a.w<=0.0 || a.z<=0 || a.z>=a.w || any(abs(a.xy)>=a.w))return result;
    float4 d=mul(cam.view_proj,float4(direction,0));
    float lengthLimit=d.w<0?min(extent,-0.99*a.w/d.w):extent;
    float4 b=a+d*lengthLimit;
    float3 scale=float3(0.5*float2(size),1.);
    float3 start=(a.xyz/a.w+float3(1,1,0))*scale;
    float3 end=(b.xyz/b.w+float3(1,1,0))*scale;
    float3 delta=end-start;
    float2 signStep=select(delta.xy<0.,float2(-1.),float2(1.));
    float2 inverse=signStep/max(abs(delta.xy),1.e-8);
    float t=exitDepthCell(start.xy,1.,signStep,start.xy,inverse);
    if(t>=1.)return result; // never left the originating texel
    uint level=0,offset=0;
    float lastFree=0;
    bool allClear=true;
    [loop]for(uint i=0;i<50;i++) {
        if(t>=1.) {
            if(allClear && lengthLimit>=extent && all(end.xy>=0) && all(end.xy<size) && end.z>0 && end.z<1) {
                result.complete=true;
                lastFree=1.;
            }
            break;
        }
        float3 q=start+t*delta;
        if(any(q.xy<0.) || any(q.xy>=size) || q.z<=0 || q.z>=1)break;
        uint2 pixel=uint2(q.xy);
        uint2 mip=depthLevelSize(size,level);
        float z;
        float raw_z;
        if(level==0) {
            raw_z=visibleDepth(vis,size,pixel);
            z=FILTER_DEPTH?min(raw_z,filteredDepth(vis,size,q.xy)):raw_z;
        } else {
            uint2 cell=pixel>>level;
            raw_z=((float*)levels)[offset+cell.y*mip.x+cell.x];
            z=raw_z;
        }
        bool descend=q.z<=z;
        if(!descend) {
            float next=exitDepthCell(q.xy,float(1u<<level),signStep,start.xy,inverse);
            // With filtered depth at full resolution, intersecting a
            // constant Z plane would recreate self-shadowing.
            if(delta.z<0 && (level>0 || !FILTER_DEPTH)) {
                float crossing=(z-start.z)/delta.z;
                descend=crossing<=next;
                next=min(next,crossing);
            }
            t=next;
        }
        if(!descend) {
            // Only certify clear intervals against unfiltered depth so `FILTER_DEPTH`
            // softening cannot over-advance `lastFree` or falsely complete behind occluders.
            float nextZ=start.z+min(t,1.)*delta.z;
            bool clearRaw=(level>0) || ((q.z>raw_z) && (delta.z>=0 || nextZ>raw_z));
            if(!clearRaw) {
                allClear=false;
            } else if(allClear) {
                lastFree=min(t,1.);
            }
            if(t>=1.) {
                if(allClear && lengthLimit>=extent && all(end.xy>=0) && all(end.xy<size) && end.z>0 && end.z<1) {
                    result.complete=true;
                }
                break;
            }
            if(level>0)offset+=mip.x*mip.y;
            if(all(mip==1u))break;
            level++;
            continue;
        }
        if(level>0) {
            level--;
            uint2 finer=depthLevelSize(size,level);
            if(level>0)offset-=finer.x*finer.y;
            continue;
        }
        if(t>=1.)break;
        float3 candidate=start+delta*t;
        if(any(candidate.xy<0) || any(candidate.xy>=size) || candidate.z<=0)break;
        uint2 px=uint2(candidate.xy);
        float depth=visibleDepth(vis,size,px);
        if(depth<=0 || depth>candidate.z*(1.+thickness))break;
        if(CERTAINTY>0 && !certainScreenHit(levels,size,candidate,delta,1.-t,CERTAINTY))break;
        result.pixel=px;
        result.distance=screenRayDistance(t,a.w,b.w,lengthLimit);
        result.hit=true;
        break;
    }
    // The last coarse cell may extend past an odd viewport. Its padded
    // area cannot certify a clear segment for a hardware continuation.
    float3 bounds=float3(size,1.);
    float3 border=select(delta>=0.,bounds,float3(0.));
    float3 exitTime=select(abs(delta)>1.e-8,abs(border-start)/max(abs(delta),1.e-8),float3(1.));
    lastFree=min(lastFree,min(exitTime.x,min(exitTime.y,exitTime.z)));
    result.freeDistance=screenRayDistance(lastFree,a.w,b.w,lengthLimit);
    return result;
}
#endif
