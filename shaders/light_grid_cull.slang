// Froxel light assignment. Stable index order keeps the stratified sampler's
// CDF reproducible across waves. Each cluster owns a count and a packed list.
// Directional lights share a single header following the cluster array.
import common;

struct LightGridPush {
    uint64_t camera_bda;
    uint64_t light_grid_bda;
    uint parent_width;
    uint build_parent;
};

[[vk::push_constant]] ConstantBuffer<LightGridPush> pc;

groupshared uint sCount;
static const uint WORDS_PER_LANE = LG_MAX_LIGHTS / (32u * 32u);
groupshared uint sHits[LG_MAX_LIGHTS / 32u];
groupshared uint sSizes[32];
groupshared uint sIndices[LG_MAX_LIGHTS];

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
    return sphereIntersectsAabb(p,r,f.bmin,f.bmax) && (coarse ||
        (all(p.xy+p.z*f.lo>=-r*f.loLength) && all(p.xy+p.z*f.hi<=r*f.hiLength)));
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
    // Lane i owns light i, i+32, ... throughout the coarse and fine passes.
    // This keeps loads contiguous and never truncates a crowded parent.
    if(pc.build_parent!=0) {
        Froxel region=makeFroxel(cam,groupID*pc.parent_width,pc.parent_width);
        uint target=parentOffset(groupID);
        [unroll]for(uint k=0;k<WORDS_PER_LANE;k++) {
            uint mask=0;
            uint first=lane+1024u*k;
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
    [unroll]for(uint k=0;k<WORDS_PER_LANE;k++)sHits[lane+k*32u]=0;
    GroupMemoryBarrierWithGroupSync();
    Froxel f=makeFroxel(cam,groupID,1);
    uint source=parentOffset(groupID/pc.parent_width);
    [unroll]for(uint k=0;k<WORDS_PER_LANE;k++) {
        uint first=lane+1024u*k;
        uint mask=0xffffffffu;
        if(pc.parent_width>1)mask=grid[source+k*32u+lane];
        [loop]while(mask!=0) {
            uint i=first+uint(firstbitlow(mask))*32u;
            if(i>=total)break;
            if(overlaps(cam,lights[i],f,false))
                InterlockedOr(sHits[i>>5u],1u<<(i&31u));
            mask&=mask-1u;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Exclusive scan of contiguous runs, independent of subgroup width.
    // Only the hit counters are shared for the prefix sum.
    uint base = lane * WORDS_PER_LANE;
    uint hits = 0u;
    [unroll]
    for (uint k = 0u; k < WORDS_PER_LANE; ++k) hits += countbits(sHits[base + k]);
    sSizes[lane] = hits;
    GroupMemoryBarrierWithGroupSync();
    uint first = 0u;
    [unroll]
    for (uint k = 0u; k < 32u; ++k) {
        if (k < lane) first += sSizes[k];
    }
    if (lane == 31u) sCount = first + hits;
    [unroll]
    for (uint k = 0u; k < WORDS_PER_LANE; ++k) {
        uint mask = sHits[base + k];
        while (mask != 0u) {
            sIndices[first++] = ((base + k) << 5u) | uint(firstbitlow(mask));
            mask &= mask - 1u;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint i = lane * LG_PER_WORD; i < sCount; i += 32u * LG_PER_WORD) {
        uint packed = 0u;
        [unroll]
        for (uint k = 0u; k < LG_PER_WORD; ++k) {
            if (i + k < sCount) packed |= sIndices[i + k] << (k * LG_INDEX_BITS);
        }
        grid[base_off + 1u + i / LG_PER_WORD] = packed;
    }
    if (lane == 0u) grid[base_off] = sCount;
}
