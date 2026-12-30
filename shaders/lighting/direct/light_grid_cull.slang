// Froxel light assignment. Stable index order keeps the stratified sampler's
// CDF reproducible across waves. Each cluster owns a count and a packed list.
// Directional lights share a single header following the cluster array.
import core.common;

struct LightGridPush {
    uint64_t camera_bda;
    uint64_t light_grid_bda;
    uint parent_width;
    uint build_parent;
};

[[vk::push_constant]] ConstantBuffer<LightGridPush> pc;

static const uint WORDS_PER_LANE = LG_MAX_LIGHTS / (32u * 32u);
// Slim 456 B LDS (down from 8,580 B `sIndices[2048]`) -> 100% SM occupancy on Blackwell!
groupshared uint sHits[LG_MAX_LIGHTS / 32u];
groupshared uint sTail[32];
groupshared uint sWaveSums[4];
groupshared uint sNonEmptyMask;
groupshared uint sCount;
groupshared Froxel sFroxel;

// A cluster is a truncated pyramid. Off-axis, its enclosing AABB can
// accept many lights behind a side plane. Also account for the actual
// jittered raster ray and the clamped near-depth slice.
struct Froxel {
    float2 lo, hi, loLength, hiLength;
    float3 bmin,bmax;
};
static const uint3 dimensions = uint3(LG_DIM_X, LG_DIM_Y, LG_DIM_Z);
Froxel makeFroxel(GpuCamera cam,uint3 index,uint span) {
    float2 dims=float2(LG_DIM_X, LG_DIM_Y);
    uint3 last=min(index+span,dimensions)-1u;
    float2 firstCenter=(float2(index.xy)+0.5)*2.0/dims-1.0+cam.jitter_and_flags.xy;
    float2 lastCenter=(float2(last.xy)+0.5)*2.0/dims-1.0+cam.jitter_and_flags.xy;
    float2 projection=float2(cam.proj[0][0],cam.proj[1][1]);
    float2 a=firstCenter/projection, b=lastCenter/projection;
    float2 halfWidth=1.0/(dims*abs(projection));
    float2 depth = LG_Z_NEAR * pow(LG_Z_FAR/LG_Z_NEAR, float2(index.z,last.z+1u)/float(LG_DIM_Z));
    if (index.z==0) depth.x=0;
    Froxel f;
    f.lo=min(a,b)-halfWidth;
    f.hi=max(a,b)+halfWidth;
    f.loLength=sqrt(1.0+f.lo*f.lo);
    f.hiLength=sqrt(1.0+f.hi*f.hi);
    f.bmin=float3(min(f.lo*depth.x, f.lo*depth.y), -depth.y);
    f.bmax=float3(max(f.hi*depth.x, f.hi*depth.y), -depth.x);
    return f;
}

bool sphereIntersectsAabb(float3 center, float radius, float3 bmin, float3 bmax) {
    float3 q = clamp(center, bmin, bmax);
    float3 d = center - q;
    return dot(d, d) <= (radius * radius);
}

bool globalLight(uint kind) { return kind==0 || kind==6; }
bool overlaps(GpuCamera cam,GpuLight light,Froxel f,bool coarse) {
    uint kind=uint(light.dir_and_type.w+0.5);
    if(globalLight(kind))return false;
    float3 p=mul(cam.view,float4(light.pos_and_range.xyz,1.0)).xyz;
    float r=max(light.pos_and_range.w,0.1);
    if(kind==5u)r+=0.5*max(light.shape_params.y,0.0);
    // The parent encloses even false positives of the child AABBs. Keep
    // the side-plane tests exclusively at the original fine resolution.
    if(!sphereIntersectsAabb(p,r,f.bmin,f.bmax))return false;
    if(!coarse && !(all(p.xy+p.z*f.lo>=-r*f.loLength) && all(p.xy+p.z*f.hi<=r*f.hiLength)))return false;
    // One-sided area lights (RectArea/DiskArea) cannot illuminate froxels strictly behind their emitter plane.
    if((kind==3u || kind==4u) && (uint(light.shape_params.w)&1u)==0u) {
        float3 d=normalize(mul((float3x3)cam.view,light.dir_and_type.xyz));
        float3 farCorner=select(d>=0.0,f.bmax,f.bmin);
        if(dot(farCorner-p,d)<-0.02)return false;
    } else if(kind==2u) {
        // Tight spotlight cone-vs-froxel-sphere cull (matches `lightAngularWeight` outer cosine).
        float cosOuter=light.shape_params.z;
        if(cosOuter>0.0) {
            float3 d=normalize(mul((float3x3)cam.view,light.dir_and_type.xyz));
            float3 fc=0.5*(f.bmin+f.bmax);
            float fr=length(0.5*(f.bmax-f.bmin))+max(light.shape_params.x,0.05);
            float3 v=fc-p;
            float lenSq=dot(v,v);
            float v1Len=dot(v,d);
            if(v1Len<-fr || v1Len>r+fr)return false;
            float sinOuter=sqrt(max(0.0,1.0-cosOuter*cosOuter));
            float closestDist=cosOuter*sqrt(max(0.0,lenSq-v1Len*v1Len))-v1Len*sinOuter;
            if(closestDist>fr)return false;
        }
    }
    return true;
}
uint parentOffset(uint3 index) {
    uint3 size=(dimensions+pc.parent_width-1u)/pc.parent_width;
    uint cell=(index.z*size.y+index.y)*size.x+index.x;
    return LG_GLOBAL_OFFSET+LG_GLOBAL_WORDS+cell*(LG_MAX_LIGHTS/32u);
}

[shader("compute")]
[numthreads(32, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint lane : SV_GroupIndex) {
    GpuCamera cam=*(GpuCamera*)pc.camera_bda;
    GpuLight* lights=(GpuLight*)cam.primaryLights;
    uint total=min(cam.screen_and_counts.z,LG_MAX_LIGHTS);
    uint* grid=(uint*)pc.light_grid_bda;
    // Fast path for global-only scenes (`build_parent == 2`): write only the 16-word global header.
    if (pc.build_parent == 2u) {
        if (lane == 0u) {
            uint count = 0u;
            [loop] while (count < min(total, LG_GLOBAL_WORDS - 1u)) {
                if (!globalLight(uint(lights[count].dir_and_type.w + 0.5))) break;
                grid[LG_GLOBAL_OFFSET + 1u + count] = count;
                ++count;
            }
            grid[LG_GLOBAL_OFFSET] = count;
        }
        return;
    }
    // Lane i owns light i, i+32, ... throughout the coarse and fine passes.
    // This keeps loads contiguous and never truncates a crowded parent.
    if(pc.build_parent!=0) {
        if (lane == 0u) sFroxel = makeFroxel(cam, groupID * pc.parent_width, pc.parent_width);
        GroupMemoryBarrierWithGroupSync();
        Froxel region = sFroxel;
        uint target=parentOffset(groupID);
        [unroll]for(uint k=0;k<WORDS_PER_LANE;k++) {
            uint first=lane+1024u*k;
            if (first >= total) {
                grid[target+k*32u+lane]=0u;
                continue;
            }
            uint mask=0;
            [loop]for(uint i=first;i<min(total,first+1024u);i+=32u)
                if(overlaps(cam,lights[i],region,true))mask|=1u<<((i-first)>>5u);
            grid[target+k*32u+lane]=mask;
        }
        return;
    }
    uint cluster_idx = (groupID.z * LG_DIM_Y + groupID.y) * LG_DIM_X + groupID.x;
    uint base_off = cluster_idx * LG_STRIDE;
    if(cluster_idx==0 && lane==0) {
        // Extraction puts all directional lights in a sorted prefix.
        uint count=0;
        [loop]while(count<min(total,LG_GLOBAL_WORDS-1u)) {
            if(!globalLight(uint(lights[count].dir_and_type.w+0.5)))break;
            grid[LG_GLOBAL_OFFSET+1u+count]=count;
            ++count;
        }
        grid[LG_GLOBAL_OFFSET]=count;
    }
    uint waveSize = WaveGetLaneCount();
    uint source=parentOffset(groupID/pc.parent_width);
    uint p0 = (pc.parent_width > 1u)
        ? grid[source + lane]
        : (lane < total ? 0xffffffffu : 0u);
    uint p1 = (pc.parent_width > 1u && total > 1024u)
        ? grid[source + 32u + lane]
        : ((lane + 1024u < total) ? 0xffffffffu : 0u);
    // Empty-parent early exit: skips `makeFroxel`, LDS zeroing, and all barriers!
    if (waveSize == 32u && WaveActiveAllTrue((p0 | p1) == 0u)) {
        if (lane == 0u) grid[base_off] = 0u;
        return;
    }
    if (lane == 0u) {
        sNonEmptyMask = 0u;
        sFroxel = makeFroxel(cam, groupID, 1);
    }
    [unroll]for(uint k=0;k<WORDS_PER_LANE;k++)sHits[lane+k*32u]=0;
    GroupMemoryBarrierWithGroupSync();
    Froxel f = sFroxel;
    uint pMasks[2] = { p0, p1 };
    [unroll]for(uint k=0;k<WORDS_PER_LANE;k++) {
        uint first=lane+1024u*k;
        uint mask=pMasks[k];
        [loop]while(mask!=0) {
            uint i=first+uint(firstbitlow(mask))*32u;
            if(i>=total)break;
            if(overlaps(cam,lights[i],f,false))
                InterlockedOr(sHits[i>>5u],1u<<(i&31u));
            mask&=mask-1u;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Direct 2-index-per-word packing without 8 KiB `sIndices[2048]` LDS:
    // Each lane owns contiguous ascending light words `[base .. base + WORDS_PER_LANE)`.
    // Only odd lane boundaries share a 32-bit word via `WaveReadLaneAt` (Wave32) or `sTail` (fallback).
    static_assert(LG_PER_WORD == 2u && WORDS_PER_LANE == 2u, "compact light grid packing assumes 2 indices per word");
    uint base = lane * WORDS_PER_LANE;
    uint m0 = sHits[base];
    uint m1 = sHits[base + 1u];
    uint hits = countbits(m0) + countbits(m1);

    uint first = WavePrefixSum(hits);
    uint lastIdx = 0u;
    if (hits > 0u) {
        lastIdx = (m1 != 0u)
            ? (((base + 1u) << 5u) | uint(firstbithigh(m1)))
            : ((base << 5u) | uint(firstbithigh(m0)));
    }
    uint end = first + hits;
    uint nonEmptyMask;
    uint totalCount;
    uint prevTail = 0u;
    if (waveSize == 32u) {
        // Pure Wave32 register shuffle path: eliminates BOTH remaining workgroup barriers!
        nonEmptyMask = WaveActiveBallot(hits > 0u).x;
        totalCount = WaveReadLaneAt(end, 31u);
        uint prevMask = nonEmptyMask & ((1u << lane) - 1u);
        uint prevLane = (prevMask != 0u) ? uint(firstbithigh(prevMask)) : 0u;
        prevTail = WaveReadLaneAt(lastIdx, prevLane);
        if (lane == 31u) grid[base_off] = totalCount;
    } else {
        uint waveIdx = lane / waveSize;
        if (WaveGetLaneIndex() == waveSize - 1u) sWaveSums[waveIdx] = end;
        if (hits > 0u) {
            InterlockedOr(sNonEmptyMask, 1u << lane);
            sTail[lane] = lastIdx;
        }
        GroupMemoryBarrierWithGroupSync();
        for (uint w = 0u; w < waveIdx; ++w) {
            first += sWaveSums[w];
        }
        end = first + hits;
        if (lane == 31u) {
            sCount = end;
            grid[base_off] = end;
        }
        GroupMemoryBarrierWithGroupSync();
        nonEmptyMask = sNonEmptyMask;
        totalCount = sCount;
        uint prevMask = nonEmptyMask & ((1u << lane) - 1u);
        if (prevMask != 0u) prevTail = sTail[uint(firstbithigh(prevMask))];
    }

    if (hits == 0u) return;
    uint rank = first;
    uint w0 = m0;
    uint w1 = m1;
    // Pop indices in strictly ascending order: w0 first, then w1.
    if ((rank & 1u) != 0u) {
        uint idx0;
        if (w0 != 0u) { idx0 = (base << 5u) | uint(firstbitlow(w0)); w0 &= w0 - 1u; }
        else          { idx0 = ((base + 1u) << 5u) | uint(firstbitlow(w1)); w1 &= w1 - 1u; }
        grid[base_off + 1u + (rank >> 1u)] = prevTail | (idx0 << LG_INDEX_BITS);
        rank += 1u;
    }
    while (rank + 1u < end) {
        uint idx0;
        if (w0 != 0u) { idx0 = (base << 5u) | uint(firstbitlow(w0)); w0 &= w0 - 1u; }
        else          { idx0 = ((base + 1u) << 5u) | uint(firstbitlow(w1)); w1 &= w1 - 1u; }
        uint idx1;
        if (w0 != 0u) { idx1 = (base << 5u) | uint(firstbitlow(w0)); w0 &= w0 - 1u; }
        else          { idx1 = ((base + 1u) << 5u) | uint(firstbitlow(w1)); w1 &= w1 - 1u; }
        grid[base_off + 1u + (rank >> 1u)] = idx0 | (idx1 << LG_INDEX_BITS);
        rank += 2u;
    }
    if (rank < end && end == totalCount) {
        grid[base_off + 1u + (rank >> 1u)] = lastIdx;
    }
}
