// Multi-Mip LDS HZB Builder (UE 5.10 `HZB.usf` style: up to 5 mips per dispatch!).
// Reverse Z keeps minima (furthest) for occlusion and maxima (nearest) for visible-surface rays.
// Exact for arbitrary non-power-of-two resolutions: ceil(N/2^k) children always stay within
// the parent 16x16 workgroup tile. Cuts 20-22 dispatches & barriers down to 4-6!
import core.common;

struct HiZPush {
    uint64_t hiz_bda;
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint src_width;
    uint src_height;
    uint src_offset;
    uint footer_offset;
    uint mode; // 0 = downsample from VisBuffer64 high 32-bit depth, 1 = downsample from previous Hi-Z mip
    uint nearest_offset;
    uint mip_count;    // 1..=5 output mips in this dispatch
    uint write_footer; // 1 on the final chunk containing the 1x1 mip
    uint dst_offsets[5];
    uint _pad;
};

[[vk::push_constant]] ConstantBuffer<HiZPush> pc;

groupshared float sFar0[256];
groupshared float sNear0[256];
groupshared float sFar1[64];
groupshared float sNear1[64];

// Reduce one 2x2 LDS pyramid level into global Hi-Z (and optionally ping-pong LDS for the next mip).
void reduceHiZLevel<let SRC_STRIDE : uint, let FROM_ZERO : bool, let WRITE_LDS : bool>(
    float* hiz,
    uint2 gid,
    uint2 gtid,
    uint2 src_sz,
    uint2 dst_sz,
    uint dst_offset,
    bool track_near
) {
    uint dst_stride = SRC_STRIDE >> 1u;
    if (gtid.x >= dst_stride || gtid.y >= dst_stride) return;
    uint2 p = gid * dst_stride + gtid;
    if (p.x >= dst_sz.x || p.y >= dst_sz.y) return;

    uint2 lim = min(uint2(SRC_STRIDE - 1u), src_sz - 1u - gid * SRC_STRIDE);
    uint2 c00 = min(gtid * 2u, lim);
    uint2 c10 = min(gtid * 2u + uint2(1u, 0u), lim);
    uint2 c01 = min(gtid * 2u + uint2(0u, 1u), lim);
    uint2 c11 = min(gtid * 2u + uint2(1u, 1u), lim);
    uint i00 = c00.y * SRC_STRIDE + c00.x;
    uint i10 = c10.y * SRC_STRIDE + c10.x;
    uint i01 = c01.y * SRC_STRIDE + c01.x;
    uint i11 = c11.y * SRC_STRIDE + c11.x;

    float farthest = FROM_ZERO
        ? min(min(sFar0[i00], sFar0[i10]), min(sFar0[i01], sFar0[i11]))
        : min(min(sFar1[i00], sFar1[i10]), min(sFar1[i01], sFar1[i11]));
    float closest = 0.0;
    if (track_near) {
        closest = FROM_ZERO
            ? max(max(sNear0[i00], sNear0[i10]), max(sNear0[i01], sNear0[i11]))
            : max(max(sNear1[i00], sNear1[i10]), max(sNear1[i01], sNear1[i11]));
    }

    uint out_idx = dst_offset + p.y * dst_sz.x + p.x;
    hiz[out_idx] = farthest;
    if (track_near) hiz[pc.nearest_offset + out_idx] = closest;

    if (WRITE_LDS) {
        uint dst_l = gtid.y * dst_stride + gtid.x;
        if (FROM_ZERO) {
            sFar1[dst_l] = farthest;
            if (track_near) sNear1[dst_l] = closest;
        } else {
            sFar0[dst_l] = farthest;
            if (track_near) sNear0[dst_l] = closest;
        }
    }
}

[shader("compute")]
[numthreads(16, 16, 1)]
void cs_main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    float* hiz = (float*)pc.hiz_bda;
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    bool track_near = pc.nearest_offset != 0u;

    // --- Level 0 (16x16 threads/WG) ---
    uint2 src_sz = uint2(pc.src_width, pc.src_height);
    uint2 sz0 = max((src_sz + 1u) / 2u, uint2(1u, 1u));
    uint2 p0 = gid.xy * 16u + gtid.xy;
    if (p0.x < sz0.x && p0.y < sz0.y) {
        float farthest = 1.0;
        float closest = 0.0;
        [unroll]
        for (uint dy = 0u; dy < 2u; ++dy) {
            [unroll]
            for (uint dx = 0u; dx < 2u; ++dx) {
                uint2 s = min(p0 * 2u + uint2(dx, dy), src_sz - 1u);
                uint src_idx = s.y * src_sz.x + s.x;
                if (pc.mode == 0u) {
                    float z = asfloat(uint(vis64[src_idx] >> 32ull));
                    farthest = min(farthest, z);
                    closest = max(closest, z);
                } else {
                    uint prev = pc.src_offset + src_idx;
                    farthest = min(farthest, hiz[prev]);
                    if (track_near) closest = max(closest, hiz[pc.nearest_offset + prev]);
                }
            }
        }
        uint out_idx = pc.dst_offsets[0] + p0.y * sz0.x + p0.x;
        hiz[out_idx] = farthest;
        if (track_near) hiz[pc.nearest_offset + out_idx] = closest;
        uint l0 = gtid.y * 16u + gtid.x;
        sFar0[l0] = farthest;
        if (track_near) sNear0[l0] = closest;
    }

    // --- Levels 1..4 (8x8 -> 4x4 -> 2x2 -> 1x1 ping-pong LDS reductions) ---
    uint2 sz1 = max((sz0 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 2u) {
        GroupMemoryBarrierWithGroupSync();
        reduceHiZLevel<16u, true, true>(hiz, gid.xy, gtid.xy, sz0, sz1, pc.dst_offsets[1], track_near);
    }

    uint2 sz2 = max((sz1 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 3u) {
        GroupMemoryBarrierWithGroupSync();
        reduceHiZLevel<8u, false, true>(hiz, gid.xy, gtid.xy, sz1, sz2, pc.dst_offsets[2], track_near);
    }

    uint2 sz3 = max((sz2 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 4u) {
        GroupMemoryBarrierWithGroupSync();
        reduceHiZLevel<4u, true, true>(hiz, gid.xy, gtid.xy, sz2, sz3, pc.dst_offsets[3], track_near);
    }

    uint2 sz4 = max((sz3 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 5u) {
        GroupMemoryBarrierWithGroupSync();
        reduceHiZLevel<2u, false, false>(hiz, gid.xy, gtid.xy, sz3, sz4, pc.dst_offsets[4], track_near);
    }

    // Final chunk stamps exact camera view_proj + world_pos + valid flag into footer.
    if (pc.write_footer != 0u && gid.x == 0u && gid.y == 0u && gtid.x == 0u && gtid.y == 0u) {
        GpuCamera cam = *(GpuCamera*)pc.camera_bda;
        [unroll]
        for (uint col = 0u; col < 4u; ++col) {
            hiz[pc.footer_offset + col * 4u + 0u] = cam.view_proj[0][col];
            hiz[pc.footer_offset + col * 4u + 1u] = cam.view_proj[1][col];
            hiz[pc.footer_offset + col * 4u + 2u] = cam.view_proj[2][col];
            hiz[pc.footer_offset + col * 4u + 3u] = cam.view_proj[3][col];
        }
        hiz[pc.footer_offset + 16u] = cam.camera_world_pos.x;
        hiz[pc.footer_offset + 17u] = cam.camera_world_pos.y;
        hiz[pc.footer_offset + 18u] = cam.camera_world_pos.z;
        hiz[pc.footer_offset + 19u] = 1.0;
    }
}
