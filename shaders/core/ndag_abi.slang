// =============================================================================
// Official UE 5.7+ Paged Unified Tri+Voxel Cluster DAG (`NDAG`), 8-Way Spatial BVH,
// Hi-Z Occlusion Culling, Feedback Hash Tables & Indirect Queue Dispatch ABI
// =============================================================================
static const uint MESHLET_FLAG_VOXEL_BRICKS   = 1u << 0;
static const uint MESHLET_FLAG_STREAMING_LEAF = 1u << 1;

static const uint ROOT_PAGE_BYTES       = 65536u;
static const uint STREAMING_PAGE_BYTES  = 131072u;
static const uint PHYS_PAGE_ROOT_BIT    = 0x80000000u;
static const uint PHYS_PAGE_INVALID     = 0xFFFFFFFFu;
static const uint CHILD_PAGE_NONE       = 0xFFFFu;

int minAxis3(float3 v) {
    return (v.x <= v.y && v.x <= v.z) ? 0 : ((v.y <= v.z) ? 1 : 2);
}

// Main and shadow triangle queues. The capacity checks in GpuSceneCache
// reserve 17 bits for instances and 15 for part+1 (0 = ASSEMBLY_PART_NONE).
// Keep the root bit at 31. Bits 28..30 encode the shadow level, zero for the main view.
uint2 packTriangleJob(uint inst, uint cluster, uint level, uint part) {
    return uint2(inst | ((part + 1u) << 17u), cluster | (level << 28u));
}

uint4 unpackTriangleJob(uint2 job) {
    return uint4(job.x & 0x1ffffu, job.y & 0x8fffffffu,
                 (job.y >> 28u) & 7u, (job.x >> 17u) - 1u);
}

uint4 loadVisTriangle(GpuVisFrameDesc vf, uint id) {
    bool first = (id & (1u << 29u)) == 0u;
    uint raw = (id >> 7u) & 0x3FFFFFu;
    bool software = (raw & VIS_DAG_SOFT_BIT) != 0u;
    uint64_t jobs = software ? (first ? vf.soft_tri_p1_bda : vf.soft_tri_p2_bda)
                             : (first ? vf.vis_tri_p1_bda : vf.vis_tri_p2_bda);
    return unpackTriangleJob(((uint2*)jobs)[raw & (VIS_DAG_SOFT_BIT - 1u)]);
}

// A hardware job identifies its first brick. Its 7-bit ordinal addresses
// contiguous occupied cells, independent of empty positions in a 4^3 brick.
uint hardwareBrickSpan(GpuMeshlet m) {
    return meshletTriangleCount(m) <= 128u ? 8u : 2u;
}

uint occupiedRank(uint lo, uint hi, uint bit) {
    uint prior = (1u << (bit & 31u)) - 1u;
    return bit < 32u ? countbits(reversebits(hi) & prior)
                     : countbits(reversebits(lo) & prior) + countbits(hi);
}

uint brickJobSlot(uint id) {
    return (id & 0x0fffffffu) >> (((id >> 28u) & 1u) != 0u ? 6u : 7u);
}

uint4 loadVisBrick(GpuVisFrameDesc vf, uint id) {
    bool first = (id & (1u << 29u)) == 0u;
    uint slot = brickJobSlot(id);
    if ((id & (1u << 28u)) != 0u) {
        return first ? ((uint4*)vf.soft_brick_p1_bda)[slot]
                     : ((uint4*)vf.soft_brick_p2_bda)[slot];
    }
    return first ? ((uint4*)vf.vis_brick_p1_bda)[slot]
                 : ((uint4*)vf.vis_brick_p2_bda)[slot];
}

// Resolve the same cell and joint used by the rasterizer. A dense group
// with more than 128 cells splits into pairs of at most 2 * 64 cells.
uint locateBrickCell(GpuVoxelBrick* bricks, GpuMeshlet m, uint id, inout uint brick) {
    GpuVoxelBrick first = bricks[brick];
    if ((id & (1u << 28u)) != 0u) {
        return first.cell_offset + occupiedRank(first.rev_occ_lo, first.rev_occ_hi, id & 63u);
    }
    uint target = first.cell_offset + (id & 127u);
    uint end = min(brick + hardwareBrickSpan(m), meshletVertexCount(m));
    [unroll] for (uint step = 4u; step != 0u; step >>= 1u) {
        uint next = min(brick + step, end - 1u);
        if (bricks[next].cell_offset <= target) brick = next;
    }
    return target;
}

// Shared UE 5.7+ `ReverseBrickBits` 4x4x4 sparse voxel brick DDA (`brick_frag` & `brick_soft_rast`).
// `CLAMP_NEAR_ZERO` clamps entry `t >= 0` for perspective camera rays; orthographic shadow rays omit it.
bool traceVoxelBrickDda<let CLAMP_NEAR_ZERO : bool>(
    float3 origin,
    float3 dir,
    uint bounds,
    uint64_t rev64,
    out uint out_bit,
    out float out_mid_t
) {
    out_bit = 0u;
    out_mid_t = 0.0;
    int3 lo = int3((uint3(bounds) >> uint3(0u, 2u, 4u)) & 3u);
    int3 hi = int3((uint3(bounds) >> uint3(6u, 8u, 10u)) & 3u) + 1;

    float3 inv = float3(0.0);
    [unroll]
    for (int a = 0; a < 3; ++a) {
        if (abs(dir[a]) < 1e-8 && (origin[a] < float(lo[a]) || origin[a] >= float(hi[a]))) return false;
        inv[a] = (dir[a] < 0.0 ? -1.0 : 1.0) / max(abs(dir[a]), 1e-8);
    }

    float3 t0 = (float3(lo) - origin) * inv;
    float3 t1 = (float3(hi) - origin) * inv;
    float3 enter = min(t0, t1);
    float3 leave = max(t0, t1);
    [unroll]
    for (int a = 0; a < 3; ++a) {
        if (abs(dir[a]) < 1e-8) {
            enter[a] = -1e30;
            leave[a] = 1e30;
        }
    }

    int axis = minAxis3(-enter);
    // Official UE `NaniteRasterizer.usf:1268` (`Ray.Time += float2(Bias, -Bias)`): inset grazing brick corners
    // by 0.04 voxel units (`dir` is unit-length in voxel space) to eliminate entry/exit FP jitter.
    float t = CLAMP_NEAR_ZERO ? max(enter[axis] + 0.04, 0.0) : (enter[axis] + 0.04);
    float t_end = min(leave.x, min(leave.y, leave.z)) - 0.04;
    if (t_end <= t) return false;

    int3 step_dir = int3(sign(dir));
    int3 cell = clamp(int3(floor(origin + dir * t)), lo, hi - 1);
    float3 next_t = (float3(cell) + select(step_dir > int3(0, 0, 0), float3(1.0), float3(0.0)) - origin) * inv;
    [unroll]
    for (int a = 0; a < 3; ++a) {
        if (abs(dir[a]) < 1e-8) next_t[a] = 1e30;
    }

    for (int step_i = 0; step_i < 12; ++step_i) {
        uint bit = uint(cell.x + 4 * cell.y + 16 * cell.z);
        int exit_axis = minAxis3(next_t);
        float exit_t = next_t[exit_axis];
        if (int64_t(rev64 << bit) < 0ll && exit_t >= t) {
            out_bit = bit;
            out_mid_t = 0.5 * (t + min(exit_t, t_end));
            return true;
        }
        if (exit_t >= t_end) break;
        cell[exit_axis] += step_dir[exit_axis];
        if (cell[exit_axis] < lo[exit_axis] || cell[exit_axis] >= hi[exit_axis]) break;
        next_t[exit_axis] += abs(inv[exit_axis]);
        t = exit_t;
    }
    return false;
}

static const uint SHADOW_BRICKS_PER_JOB = 16u;
static const uint MESH_ROW_GROUPS  = DAG_ROW_GROUPS;
static const uint BVH_FANOUT       = DAG_FANOUT;
static const uint BVH_NODES_PER_WG = 64u / BVH_FANOUT; // 64 threads / 8 lanes per node

uint64_t geomPageBdaFromTables(uint64_t root_table_bda, uint64_t stream_table_bda, uint packed) {
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    if ((packed & PHYS_PAGE_ROOT_BIT) != 0u) {
        uint64_t base = ((uint64_t*)root_table_bda)[phys_slot / GEOM_ROOT_BANK_PAGES];
        return base + uint64_t(phys_slot % GEOM_ROOT_BANK_PAGES) * uint64_t(ROOT_PAGE_BYTES);
    }
    uint64_t base = ((uint64_t*)stream_table_bda)[phys_slot / GEOM_STREAM_BANK_PAGES];
    return base + uint64_t(phys_slot % GEOM_STREAM_BANK_PAGES) * uint64_t(STREAMING_PAGE_BYTES);
}

uint64_t geomPageBda(GpuCamera cam, uint packed) {
    return geomPageBdaFromTables(cam.geom_root_table_bda, cam.geom_stream_pool_bda, packed);
}

uint geomPageLocalCluster(uint packed) {
    return packed & 0x1FFu;
}

uint64_t lookupGeomPageClusterAddr(uint64_t root_table_bda, uint64_t stream_table_bda, uint packed) {
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    uint local_c = geomPageLocalCluster(packed);
    uint64_t table = ((packed & PHYS_PAGE_ROOT_BIT) != 0u) ? root_table_bda : stream_table_bda;
    if (table == 0ull) return 0ull;
    return ((uint64_t*)table)[uint64_t(phys_slot) * 512ull + uint64_t(local_c)];
}

void fetchPagedCluster(
    GpuCamera cam,
    uint packed,
    out uint64_t out_page_bda,
    out GpuGeomPageHeader out_hdr,
    out GpuMeshlet out_m
) {
    out_page_bda = geomPageBda(cam, packed);
    out_hdr = *(GpuGeomPageHeader*)out_page_bda;
    uint local_c = geomPageLocalCluster(packed);
    out_m = ((GpuMeshlet*)(out_page_bda + uint64_t(out_hdr.meshlets_off)))[local_c];
}

// Only compare brick references from the same pass and rasterizer.
// The order of the transient scatter queue can change even with a fixed camera.
bool preferBrickHit(GpuCamera cam, uint4* jobs, uint candidate, uint incumbent) {
    uint4 a = jobs[brickJobSlot(candidate)];
    uint4 b = jobs[brickJobSlot(incumbent)];
    if (a.x != b.x) return a.x > b.x;
    if (a.w != b.w) return a.w > b.w;
    if (a.y != b.y) {
        if ((a.y >> 9u) != (b.y >> 9u)) {
            uint pageA = (*(GpuGeomPageHeader*)geomPageBda(cam, a.y)).resource_page_idx;
            uint pageB = (*(GpuGeomPageHeader*)geomPageBda(cam, b.y)).resource_page_idx;
            if (pageA != pageB) return pageA > pageB;
        }
        return geomPageLocalCluster(a.y) > geomPageLocalCluster(b.y);
    }
    if (a.z != b.z) return a.z > b.z;
    uint mask = (candidate & (1u << 28u)) != 0u ? 63u : 127u;
    return (candidate & mask) > (incumbent & mask);
}

// Raster invocations compete for a single packed key. Only the racing
// prechecks need an atomic read; subsequent render passes read after a barrier.
uint64_t loadContestedVisibility(uint64_t* vis, uint pixel) {
    return ((Atomic<uint64_t>*)vis)[pixel].load();
}

void writeBrickHit(uint64_t camera_bda, uint64_t* vis64, uint px, uint4* jobs, float depth, uint id) {
    uint64_t hit = packVis64(depth, id);
    uint64_t old = loadContestedVisibility(vis64, px);
    for (;;) {
        if ((hit >> 28ull) == (old >> 28ull)) {
            if (!preferBrickHit(*(GpuCamera*)camera_bda, jobs, id, uint(old))) return;
        } else if (hit <= old) {
            return;
        }
        uint64_t observed;
        InterlockedCompareExchange(vis64[px], old, hit, observed);
        if (observed == old) return;
        old = observed;
    }
}

// Mark a resident 128 KiB streaming physical page hot in the GPU LRU keep-alive bitmask!
void markGeomPageUsed(GpuCamera cam, uint packed) {
    if ((packed & PHYS_PAGE_ROOT_BIT) != 0u || packed == PHYS_PAGE_INVALID || cam.geom_page_used_bits_bda == 0) {
        return;
    }
    uint phys_slot = (packed >> 9u) & 0x3FFFFFu;
    if (phys_slot >= GEOM_MAX_STREAM_PAGES) return;
    uint word_idx = phys_slot >> 5u;
    uint bit_mask = 1u << (phys_slot & 31u);
    uint* bits = (uint*)cam.geom_page_used_bits_bda;
    Atomic<uint>* used = (Atomic<uint>*)bits;
    if (WaveActiveAllEqual(word_idx)) {
        uint combined = WaveActiveBitOr(bit_mask);
        if (WaveIsFirstLane() && (used[word_idx].load() & combined) != combined) {
            uint dummy;
            InterlockedOr(bits[word_idx], combined, dummy);
        }
    } else if ((used[word_idx].load() & bit_mask) == 0u) {
        uint dummy;
        InterlockedOr(bits[word_idx], bit_mask, dummy);
    }
}

// Independent feedback tables share this format. Slot zero counts failed
// probes. All concurrent key and weight accesses are device-scope atomics.
void requestPageConst<let ACCUMULATE:bool>(uint64_t bda, uint mask, uint key, uint weight) {
    uint* table = (uint*)bda;
    Atomic<uint>* cells = (Atomic<uint>*)table;
    uint hash = key * 2654435761u;
    hash ^= hash >> 16u;
    for (uint p = 0u; p < 32u; ++p) {
        uint offset = 2u + 2u * ((hash + p) & mask);
        uint existing = cells[offset].load();
        if (existing != key) {
            if (existing != 0u) continue;
            uint prev;
            InterlockedCompareExchange(table[offset], 0u, key, prev);
            if (prev != 0u && prev != key) continue;
        }
        if (ACCUMULATE) InterlockedAdd(table[offset + 1u], weight);
        else if (cells[offset + 1u].load() < weight) InterlockedMax(table[offset + 1u], weight);
        return;
    }
    InterlockedAdd(table[0], 1u);
}

// Mirrors pack_svt_tile_key. Invalid coordinates never alias another texture or mip.
uint svtTileKey(uint id,uint mip,uint x,uint y) {
    if (id >= (1u<<SVT_SLOT_BITS) || mip >= (1u<<SVT_MIP_BITS) ||
        max(x,y) >= (1u<<SVT_COORD_BITS)) return 0;
    return ((id<<SVT_SLOT_SHIFT) | (mip<<SVT_MIP_SHIFT) | (y<<SVT_COORD_BITS) | x)+1u;
}

// Rank an already visible fallback at its own depth. A shared LOD sphere
// can cross the near plane and saturate the integer queue for an entire
// district. Bound the local benefit by this cluster's diameter and use
// the geometric mean of that projected benefit and pixels per world unit.
// This score must never be used to accept or reject a cut.
float visiblePageScore(float worldError, float radius, float pixelsPerUnit) {
    return pixelsPerUnit * sqrt(max(0.0, min(worldError, 2.0 * radius)));
}

void emitGeomPageRequest(GpuCamera cam, uint asset, uint page, float score, bool shadow) {
    if (cam.geom_feedback_bda == 0 || page == CHILD_PAGE_NONE || (shadow && cam.shadow_streaming == 0u)) return;
    uint key = ((asset << 16u) | page) + 1u;
    uint priority = uint(clamp(score * 64.0, 1.0, 32700.0)) + (shadow ? 0u : 32768u);
    requestPageConst<false>(cam.geom_feedback_bda, cam.feedback_mask, key, priority);
}

// Official UE Nanite Skinning Culling Bounds (`NaniteClusterCulling.usf:155-221`)
float3 transformAabbExtent(float4x4 m, float3 ext) {
    return float3(
        abs(m[0][0]) * ext.x + abs(m[0][1]) * ext.y + abs(m[0][2]) * ext.z,
        abs(m[1][0]) * ext.x + abs(m[1][1]) * ext.y + abs(m[1][2]) * ext.z,
        abs(m[2][0]) * ext.x + abs(m[2][1]) * ext.y + abs(m[2][2]) * ext.z
    );
}

// Official UE Logarithmic Depth Bucket Mapping (`NaniteClusterCulling.usf:299-312`)
// Maps view-space forward depth `Z` into `[0..63]` (`0` = closest, `63` = farthest)
// for Front-to-Back depth-bucketed voxel rasterization with Early-Z rejection!
uint depthToBucket(float view_z) {
    const float MIN_Z = 2.0;
    const float MAX_Z = 2500.0;
    float cz = clamp(view_z, MIN_Z, MAX_Z);
    const float A = 1.0 / (log2(MAX_Z) - log2(MIN_Z));
    const float B = -log2(MIN_Z) * A;
    float t = log2(cz) * A + B;
    return uint(clamp(int(floor(t * float(DEPTH_BUCKET_COUNT))), 0, int(DEPTH_BUCKET_COUNT) - 1));
}

// 5-plane Reverse-Z camera frustum sphere test
bool sphereVisibleFrustum(GpuCamera cam, float3 center_rel, float radius) {
    [unroll]
    for (int i = 0; i < 5; ++i) {
        float4 p = cam.frustum_planes[i];
        if (dot(p.xyz, center_rel) + p.w < -radius) return false;
    }
    return true;
}

float cameraFocalPixels(GpuCamera cam) {
    return 0.5 * max(
        float(cam.screen_and_counts.y) * abs(cam.proj[1][1]),
        float(cam.screen_and_counts.x) * abs(cam.proj[0][0])
    );
}

bool fitsMicroTriangleBudget(uint flags, float span, float limit, bool masked, bool deformed) {
    // Quantized average box work. A second cost limit handles diagonal
    // slivers, overdraw and less predictable bounds after skinning.
    float footprint = float((flags >> 2u) & 0x3fffu) * (1.0/16383.0);
    float work = span * span * footprint;
    return !masked && limit > 0 && span <= limit && work <= (deformed ? 6.0 : 9.0);
}

// Raster workload is bounded by the whole sphere. For sample coverage we
// can intersect it with a tighter oriented box on rigid, undisplaced meshes.
// Both bounds use the same jittered projection as the raster pass.
struct ClusterProjection {
    bool inFront;
    bool touchesSample;
    float extentPx;
    float pixelsPerUnit;
};
ClusterProjection projectCluster(GpuCamera cam, float4 bounds, bool rigid,
                                 float3x3 model, float3 boxExtent) {
    float4 clip=mul(cam.view_proj,float4(bounds.xyz,1));
    float3 rw=cam.view_proj[3].xyz;
    float radius=bounds.w;
    float minW=clip.w-radius*length(rw);
    if (minW<=cam.cull_limits.w ||
        clip.w-clip.z<=radius*length(rw-cam.view_proj[2].xyz)) {
        ClusterProjection nearPlane={false,true,1e30,1e30};
        return nearPlane;
    }
    float2 ndc=clip.xy/clip.w;
    float3 gx=cam.view_proj[0].xyz-ndc.x*rw;
    float3 gy=cam.view_proj[1].xyz-ndc.y*rw;
    float2 size=float2(cam.screen_and_counts.xy);
    float2 toPixels=(0.5*size)/minW;
    float2 bound=float2(length(gx),length(gy))*toPixels;
    float scale=max(bound.x,bound.y);
    float2 reach=radius*bound;
    if (rigid) {
        float2 box=float2(dot(abs(mul(gx,model)),boxExtent),
                          dot(abs(mul(gy,model)),boxExtent));
        reach=min(reach,box*toPixels);
    }
    float2 offset=abs(frac((ndc*0.5+0.5)*size)-0.5);
    bool hit=all(offset<=reach+(1.0/64.0+size*2e-6));
    ClusterProjection result={true,hit,2.0*radius*scale,scale*(clip.w/minW)};
    return result;
}

struct HiZUniformHeader {
    float4x4 vp;
    float3   rebase_delta;
    uint     max_mip;
    uint     valid;
};

HiZUniformHeader loadHiZUniformHeader(
    GpuCamera cam,
    uint64_t hiz_bda,
    uint hiz_width,
    uint hiz_height,
    uint hiz_footer_offset,
    bool use_prev_rebase
) {
    HiZUniformHeader h = (HiZUniformHeader)0;
    h.valid = 0u;
    if (hiz_bda == 0 || hiz_width == 0u || hiz_height == 0u) return h;
    if (use_prev_rebase && (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) != 0u) return h;

    float* hiz = (float*)hiz_bda;
    if (hiz[hiz_footer_offset + 19u] < 0.5) return h;

    float4 c0 = float4(hiz[hiz_footer_offset +  0u], hiz[hiz_footer_offset +  1u], hiz[hiz_footer_offset +  2u], hiz[hiz_footer_offset +  3u]);
    float4 c1 = float4(hiz[hiz_footer_offset +  4u], hiz[hiz_footer_offset +  5u], hiz[hiz_footer_offset +  6u], hiz[hiz_footer_offset +  7u]);
    float4 c2 = float4(hiz[hiz_footer_offset +  8u], hiz[hiz_footer_offset +  9u], hiz[hiz_footer_offset + 10u], hiz[hiz_footer_offset + 11u]);
    float4 c3 = float4(hiz[hiz_footer_offset + 12u], hiz[hiz_footer_offset + 13u], hiz[hiz_footer_offset + 14u], hiz[hiz_footer_offset + 15u]);
    h.vp = float4x4(
        float4(c0.x, c1.x, c2.x, c3.x),
        float4(c0.y, c1.y, c2.y, c3.y),
        float4(c0.z, c1.z, c2.z, c3.z),
        float4(c0.w, c1.w, c2.w, c3.w)
    );
    if (use_prev_rebase) {
        float3 prev_cam = float3(
            hiz[hiz_footer_offset + 16u],
            hiz[hiz_footer_offset + 17u],
            hiz[hiz_footer_offset + 18u]
        );
        h.rebase_delta = cam.camera_world_pos.xyz - prev_cam;
    } else {
        h.rebase_delta = float3(0.0);
    }
    uint max_dim = max(hiz_width, hiz_height);
    h.max_mip = (max_dim > 1u) ? min(uint(firstbithigh(max_dim - 1u)) + 1u, 15u) : 0u;
    h.valid = 1u;
    return h;
}

bool projectHiZSphereRect(
    float4x4 vp,
    float3 c,
    float radius,
    uint2 sz0,
    float2 halfViewport,
    out uint2 out_a,
    out uint2 out_b,
    out float out_nearest_z
) {
    out_a = uint2(0u);
    out_b = uint2(0u);
    out_nearest_z = 0.0;

    float2 ndc_lo = float2(1.0, 1.0);
    float2 ndc_hi = float2(-1.0, -1.0);
    float nearest_z = 0.0;

    // 1 matmul + 7 additions in a binary tree (exact corner sums, minimal live VGPRs).
    float4 p00 = mul(vp, float4(c - float3(radius), 1.0));
    float span = 2.0 * radius;
    float4 dx_c = float4(vp[0][0], vp[1][0], vp[2][0], vp[3][0]) * span;
    float4 dy_c = float4(vp[0][1], vp[1][1], vp[2][1], vp[3][1]) * span;
    float4 dz_c = float4(vp[0][2], vp[1][2], vp[2][2], vp[3][2]) * span;
    float4 p10 = p00 + dx_c;
    float4 p01 = p00 + dy_c;
    float4 p11 = p10 + dy_c;
    float4 base4[4] = { p00, p10, p01, p11 };
    [unroll]
    for (uint i = 0u; i < 4u; ++i) {
        float4 a = base4[i];
        float4 b = a + dz_c;
        if (min(a.w, b.w) <= 0.05 || max(a.z - a.w, b.z - b.w) >= 0.0) return false;
        float inv_wa = rcp(a.w);
        float inv_wb = rcp(b.w);
        float2 ndc_a = a.xy * inv_wa;
        float2 ndc_b = b.xy * inv_wb;
        ndc_lo = min(ndc_lo, min(ndc_a, ndc_b));
        ndc_hi = max(ndc_hi, max(ndc_a, ndc_b));
        nearest_z = max(nearest_z, max(a.z * inv_wa, b.z * inv_wb));
    }

    float2 uv_lo = saturate(ndc_lo * 0.5 + 0.5);
    float2 uv_hi = saturate(ndc_hi * 0.5 + 0.5);
    if (ndc_hi.x < -1.0 || ndc_lo.x > 1.0 || ndc_hi.y < -1.0 || ndc_lo.y > 1.0
        || uv_lo.x > uv_hi.x || uv_lo.y > uv_hi.y) {
        return false;
    }

    out_a = min(uint2(floor(uv_lo * halfViewport)), sz0 - 1u);
    out_b = min(uint2(ceil(uv_hi * halfViewport)), sz0 - 1u);
    out_nearest_z = nearest_z;
    return true;
}

// UE5 `MipLevelForRect`: O(1) `firstbithigh` exact mip selection for arbitrary NPOT pyramids.
uint hizMipForRect(uint2 a, uint2 b, uint max_mip) {
    uint dmax = max(b.x - a.x, b.y - a.y);
    uint mip = (dmax > 1u) ? uint(firstbithigh(dmax)) : 0u;
    if (((b.x >> mip) - (a.x >> mip)) > 1u || ((b.y >> mip) - (a.y >> mip)) > 1u) {
        mip += 1u;
    }
    return min(mip, max_mip);
}

// Branchless 4-tap parallel Hi-Z furthest-depth fetch (exact for `(b - a) <= (1, 1)`).
float hizFetch4Tap(float* hiz, uint offset, uint stride_x, uint2 a, uint2 b) {
    uint r0 = offset + a.y * stride_x;
    uint r1 = offset + b.y * stride_x;
    float z00 = hiz[r0 + a.x];
    float z10 = hiz[r0 + b.x];
    float z01 = hiz[r1 + a.x];
    float z11 = hiz[r1 + b.x];
    return min(1.0, min(min(z00, z10), min(z01, z11)));
}

// The first pass reprojects the previous-pose bounds, the second
// compares the current bounds with the intermediate reverse-Z pyramid.
bool sphereOccludedByHiZ(
    GpuCamera cam,
    uint64_t hiz_bda,
    uint hiz_width,
    uint hiz_height,
    uint hiz_footer_offset,
    float3 center_rel,
    float radius,
    bool use_prev_rebase
) {
    if (radius > 92.0 || length(center_rel) < (radius + 4.5)) return false;
    HiZUniformHeader hdr = loadHiZUniformHeader(
        cam, hiz_bda, hiz_width, hiz_height, hiz_footer_offset, use_prev_rebase
    );
    if (hdr.valid == 0u) return false;

    uint2 sz = uint2(hiz_width, hiz_height);
    uint2 a, b;
    float nearest_z;
    if (!projectHiZSphereRect(
        hdr.vp, center_rel + hdr.rebase_delta, radius, sz,
        0.5 * float2(cam.screen_and_counts.xy), a, b, nearest_z
    )) {
        return false;
    }

    uint mip = hizMipForRect(a, b, hdr.max_mip);
    a >>= mip;
    b >>= mip;
    uint offset = 0u;
    for (uint k = 0u; k < mip; ++k) {
        offset += sz.x * sz.y;
        sz = (sz + 1u) >> 1u;
    }
    float farthest = hizFetch4Tap((float*)hiz_bda, offset, sz.x, a, b);
    return (nearest_z + 0.000012) < farthest;
}

void decodeTradTri(GpuVisFrameDesc vf, uint id, out uint inst_idx, out uint prim_id) {
    if ((id >> 30u) == VIS_KIND_DIRECT_TRI) {
        inst_idx = (id & 0x3FFFFFFFu) >> VIS_DIRECT_PRIM_BITS;
        prim_id = id & ((1u << VIS_DIRECT_PRIM_BITS) - 1u);
    } else {
        uint slot = (id & 0x1FFFFFFFu) >> VIS_INDEXED_PRIM_BITS;
        uint entry = ((id >> 29u) & 1u) == 0u
            ? ((uint*)vf.trad_vis_p1_bda)[slot]
            : ((uint*)vf.trad_vis_p2_bda)[slot];
        inst_idx = entry & ((1u << (30u - VIS_DIRECT_PRIM_BITS)) - 1u);
        prim_id = ((entry >> (30u - VIS_DIRECT_PRIM_BITS)) << VIS_INDEXED_PRIM_BITS)
                | (id & ((1u << VIS_INDEXED_PRIM_BITS) - 1u));
    }
}

// Decode `(instance_idx, assembly_part_slot)` from canonical 64-bit Visibility Buffer `vis_id` across ALL 4 geometry kinds!
void decodeVisInstanceAndPart(
    GpuVisFrameDesc vf,
    uint vis_id,
    out uint out_inst_idx,
    out uint out_part_slot
) {
    uint kind = vis_id >> 30u;
    if (kind == VIS_KIND_DAG_TRI) {
        uint4 job = loadVisTriangle(vf, vis_id);
        out_inst_idx = job.x;
        out_part_slot = job.w;
    } else if (kind == VIS_KIND_BRICK) {
        uint4 job = loadVisBrick(vf, vis_id);
        out_inst_idx = job.x;
        out_part_slot = job.w;
    } else {
        uint prim_id;
        decodeTradTri(vf, vis_id, out_inst_idx, prim_id);
        out_part_slot = ASSEMBLY_PART_NONE;
    }
}

// The reservation leader owns [first, end). Ranges are disjoint but may be
// published out of order. Only growth needs an atomic max; the reservation
// starting at zero is the sole writer of dimensions that stay at one.
void growGridIndirect(uint* args, uint first, uint end) {
    if (end <= first) return;
    if (first < MESH_ROW_GROUPS)
        InterlockedMax(args[0], min(end, MESH_ROW_GROUPS));
    uint oldRows = (first + MESH_ROW_GROUPS - 1u) / MESH_ROW_GROUPS;
    uint newRows = (end + MESH_ROW_GROUPS - 1u) / MESH_ROW_GROUPS;
    if (newRows > oldRows) InterlockedMax(args[1], newRows);
    if (first == 0u) args[2] = 1u;
}

// Scatter and software-brick passes consume 64 jobs per group on X.
void growBrickIndirect(uint* args, uint first, uint end) {
    uint groups = (end + 63u) / 64u;
    if (groups > (first + 63u) / 64u) InterlockedMax(args[0], groups);
    if (first == 0u) {
        args[1] = 1u;
        args[2] = 1u;
    }
}
