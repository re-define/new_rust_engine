// Interactive & Offline Nanite CLOD / Cluster / 4x4x4 Voxel / GBuffer Debug Visualizer
// Runs only when `debug_view != Lit` (zero overhead in normal lit rendering).
import core.common;

static const uint DEBUG_VIEW_LIT      = 0u;
static const uint DEBUG_VIEW_CLUSTERS = 1u;
static const uint DEBUG_VIEW_CLOD     = 2u;
static const uint DEBUG_VIEW_VOXELS   = 3u;
// Mode 4 = VisBuf (per-primitive/cell hash, handled by default else branch below).
static const uint DEBUG_VIEW_NORMALS  = 5u;
static const uint DEBUG_VIEW_ROUGH    = 6u;
static const uint DEBUG_VIEW_MOTION   = 7u;

struct DebugViewPush {
    uint64_t camera_bda;
    uint64_t vis_frame_bda;
    uint gbuf_normal_slot;
    uint motion_slot;
    uint ldr_slot;
    uint width;
    uint height;
    uint mode;
};

[[vk::push_constant]] ConstantBuffer<DebugViewPush> pc;

float3 hsvToRgb(float h, float s, float v) {
    float3 k = float3(1.0, 2.0 / 3.0, 1.0 / 3.0);
    float3 p = abs(frac(float3(h, h, h) + k) * 6.0 - 3.0);
    return v * lerp(float3(1.0, 1.0, 1.0), saturate(p - 1.0), s);
}

float3 hashColor(uint seed, float sat, float val) {
    uint h = mixBits(seed);
    float hue = float(h & 0xFFFFu) / 65535.0;
    float sv = 0.85 + 0.15 * (float((h >> 16u) & 0xFFu) / 255.0);
    float vv = 0.82 + 0.18 * (float((h >> 24u) & 0xFFu) / 255.0);
    return hsvToRgb(hue, saturate(sat * sv), saturate(val * vv));
}

float3 clodErrorColor(GpuMeshlet m) {
    if ((m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u) {
        return float3(0.84, 0.98, 1.0); // Streaming cut leaf (waiting for finer page)
    }
    if (m.cluster_error <= 1e-6) {
        return float3(0.14, 0.44, 0.96); // LOD 0 (finest leaf, zero geometric error)
    }
    float relErr = m.cluster_error / max(m.lod_sphere.w, 1e-3);
    if (relErr < 0.008) {
        return float3(0.06, 0.84, 0.82); // LOD 1 (fine simplification)
    }
    if (relErr < 0.025) {
        return float3(0.18, 0.88, 0.28); // LOD 2 (mid CLOD)
    }
    if (relErr < 0.075 && !meshletIsRootCut(m)) {
        return float3(0.98, 0.86, 0.12); // LOD 3 (coarse CLOD)
    }
    return float3(0.98, 0.32, 0.10); // LOD 4+ / root triangle cut
}

float voxelCellChecker(uint cell_bit) {
    uint cx = cell_bit & 3u;
    uint cy = (cell_bit >> 2u) & 3u;
    uint cz = (cell_bit >> 4u) & 3u;
    return ((cx ^ cy ^ cz) & 1u) != 0u ? 1.10 : 0.76;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    if (pc.mode == DEBUG_VIEW_LIT || pc.mode > DEBUG_VIEW_MOTION) return;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;
    uint2 renderSize = cam.screen_and_counts.xy;
    uint2 rpx = min(
        uint2((float2(tid.xy) + 0.5) * float2(renderSize) / float2(pc.width, pc.height)),
        renderSize - 1u
    );

    uint64_t v64 = ((uint64_t*)vf.vis64_bda)[rpx.y * renderSize.x + rpx.x];

    if (pc.mode == DEBUG_VIEW_MOTION) {
        if (v64 == 0ull) {
            float4 existingLdr = gStorageImages[pc.ldr_slot][tid.xy];
            gStorageImages[pc.ldr_slot][tid.xy] = float4(existingLdr.rgb * 0.25, 1.0);
            return;
        }
        float4 mv = gTextures[pc.motion_slot].Load(int3(rpx, 0));
        float2 vel = saturate(abs(mv.xy) * 28.0);
        float tagVis = mv.z > 0.0 ? 0.15 : 0.45;
        gStorageImages[pc.ldr_slot][tid.xy] = float4(vel.x, vel.y, tagVis, 1.0);
        return;
    }

    if (v64 == 0ull) {
        // Dim sky/background slightly so geometry false-color overlays stay crisp.
        float4 existingLdr = gStorageImages[pc.ldr_slot][tid.xy];
        gStorageImages[pc.ldr_slot][tid.xy] = float4(existingLdr.rgb * 0.30, 1.0);
        return;
    }

    float4 nPacked = gTextures[pc.gbuf_normal_slot].Load(int3(rpx, 0));
    float3 N = float3(0.0, 1.0, 0.0);
    float rough = 0.5;
    float sggxAlpha = 0.0;
    bool isSggx = false;
    bool hasNormal = unpackGbufNormal(nPacked, N, rough, isSggx, sggxAlpha);

    if (pc.mode == DEBUG_VIEW_NORMALS) {
        float3 col = hasNormal ? saturate(N * 0.5 + 0.5) : float3(0.0);
        gStorageImages[pc.ldr_slot][tid.xy] = float4(col, 1.0);
        return;
    }

    if (pc.mode == DEBUG_VIEW_ROUGH) {
        float3 col = float3(rough, rough, rough);
        if (isSggx) {
            col = lerp(col, float3(0.15, 0.88, 0.95), 0.35);
        }
        gStorageImages[pc.ldr_slot][tid.xy] = float4(saturate(col), 1.0);
        return;
    }

    // Subtle directional shading preserves 3D readability across all false-color views.
    float shade = hasNormal
        ? (0.48 + 0.52 * saturate(dot(N, normalize(float3(0.35, 0.80, 0.48))) * 0.5 + 0.5))
        : 0.75;

    uint vis_id = uint(v64 & 0xFFFFFFFFull);
    uint kind = vis_id >> 30u;

    float3 color = float3(0.25, 0.25, 0.25);

    if (kind == VIS_KIND_DAG_TRI) {
        bool isSoft = ((vis_id >> 7u) & VIS_DAG_SOFT_BIT) != 0u;
        uint triIdx = vis_id & 0x7Fu;
        uint4 job = loadVisTriangle(vf, vis_id);
        uint64_t pageBda;
        GpuGeomPageHeader hdr;
        GpuMeshlet m;
        fetchPagedCluster(cam, job.y, pageBda, hdr, m);
        uint localCluster = geomPageLocalCluster(job.y);
        uint clusterSeed = (job.x * 19349663u) ^ (job.w * 83492791u)
                         ^ (hdr.resource_page_idx * 2654435761u) ^ (localCluster * 2246822519u);

        if (pc.mode == DEBUG_VIEW_CLUSTERS) {
            color = hashColor(clusterSeed, 0.82, 0.96);
        } else if (pc.mode == DEBUG_VIEW_CLOD) {
            float jitter = 0.92 + 0.14 * (float(mixBits(clusterSeed) & 255u) / 255.0);
            color = saturate(clodErrorColor(m) * jitter);
        } else if (pc.mode == DEBUG_VIEW_VOXELS) {
            float jitter = 0.90 + 0.16 * (float(mixBits(clusterSeed) & 255u) / 255.0);
            color = isSoft
                ? saturate(float3(0.12, 0.88, 0.42) * jitter) // SW Micro-Triangle Cluster
                : saturate(float3(0.16, 0.52, 0.94) * jitter); // HW Mesh-Shader Triangle Cluster
        } else {
            // DEBUG_VIEW_VISBUF: per-triangle hash
            color = hashColor(clusterSeed ^ (triIdx * 73856093u), 0.85, 0.95);
        }
    } else if (kind == VIS_KIND_BRICK) {
        uint isSoft = (vis_id >> 28u) & 1u;
        uint cellBit = vis_id & 63u;
        uint4 job = loadVisBrick(vf, vis_id);
        uint brickInCluster = job.z;
        uint64_t pageBda;
        GpuGeomPageHeader hdr;
        GpuMeshlet m;
        fetchPagedCluster(cam, job.y, pageBda, hdr, m);
        if (isSoft == 0u) {
            GpuVoxelBrick* bricks = (GpuVoxelBrick*)(pageBda + uint64_t(hdr.bricks_off)) + meshletVertexOffset(m);
            uint cell = locateBrickCell(bricks, m, vis_id, brickInCluster);
            GpuVoxelBrick brick = bricks[brickInCluster];
            uint rank = cell - brick.cell_offset;
            uint low = countbits(brick.rev_occ_hi);
            uint mask = reversebits(rank < low ? brick.rev_occ_hi : brick.rev_occ_lo);
            uint offset = rank < low ? 0u : 32u;
            if (rank >= low) rank -= low;
            for (uint j = 0; j < rank; ++j) mask &= mask - 1u;
            cellBit = offset + firstbitlow(mask);
        }
        uint localCluster = geomPageLocalCluster(job.y);
        uint clusterSeed = (job.x * 19349663u) ^ (job.w * 83492791u)
                         ^ (hdr.resource_page_idx * 2654435761u) ^ (localCluster * 2246822519u);
        uint brickSeed = clusterSeed ^ (brickInCluster * 3266489917u);
        float checker = voxelCellChecker(cellBit);

        if (pc.mode == DEBUG_VIEW_CLUSTERS) {
            color = saturate(hashColor(clusterSeed, 0.90, 0.98) * checker);
        } else if (pc.mode == DEBUG_VIEW_CLOD) {
            float3 base = (isSoft != 0u) ? float3(0.68, 0.18, 0.98) : float3(0.96, 0.16, 0.84);
            color = saturate(base * checker);
        } else if (pc.mode == DEBUG_VIEW_VOXELS) {
            float brickMod = 0.88 + 0.20 * (float(mixBits(brickSeed) & 255u) / 255.0);
            float3 base = (isSoft != 0u)
                ? float3(1.00, 0.56, 0.08) // SW 4x4x4 Voxel Brick
                : float3(1.00, 0.16, 0.72); // HW 4x4x4 Voxel Brick
            color = saturate(base * brickMod * checker);
        } else {
            // DEBUG_VIEW_VISBUF: per-voxel-cell hash
            color = hashColor(brickSeed ^ (cellBit * 73856093u), 0.90, 0.96);
        }
    } else {
        // Traditional indexed / direct triangle (non-DAG / HLOD fallback)
        uint instIdx, primId;
        decodeTradTri(vf, vis_id, instIdx, primId);
        if (pc.mode == DEBUG_VIEW_CLUSTERS) {
            float v = 0.28 + 0.14 * (float(mixBits(instIdx) & 255u) / 255.0);
            color = float3(v, v * 1.04, v * 1.12);
        } else if (pc.mode == DEBUG_VIEW_CLOD || pc.mode == DEBUG_VIEW_VOXELS) {
            float v = 0.26 + 0.08 * (float(mixBits(instIdx) & 255u) / 255.0);
            color = float3(v, v * 1.04, v * 1.10);
        } else {
            color = hashColor((instIdx * 19349663u) ^ (primId * 73856093u), 0.75, 0.85);
        }
    }

    gStorageImages[pc.ldr_slot][tid.xy] = float4(saturate(color * shade), 1.0);
}
