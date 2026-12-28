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

    // --- Level 1 (8x8 threads/WG) ---
    uint2 sz1 = max((sz0 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 2u) {
        GroupMemoryBarrierWithGroupSync();
        if (gtid.x < 8u && gtid.y < 8u) {
            uint2 p1 = gid.xy * 8u + gtid.xy;
            if (p1.x < sz1.x && p1.y < sz1.y) {
                uint2 lim = min(uint2(15u, 15u), sz0 - 1u - gid.xy * 16u);
                uint2 c00 = min(gtid.xy * 2u, lim);
                uint2 c10 = min(gtid.xy * 2u + uint2(1u, 0u), lim);
                uint2 c01 = min(gtid.xy * 2u + uint2(0u, 1u), lim);
                uint2 c11 = min(gtid.xy * 2u + uint2(1u, 1u), lim);
                uint i00 = c00.y * 16u + c00.x, i10 = c10.y * 16u + c10.x;
                uint i01 = c01.y * 16u + c01.x, i11 = c11.y * 16u + c11.x;
                float farthest = min(min(sFar0[i00], sFar0[i10]), min(sFar0[i01], sFar0[i11]));
                float closest = track_near ? max(max(sNear0[i00], sNear0[i10]), max(sNear0[i01], sNear0[i11])) : 0.0;
                uint out_idx = pc.dst_offsets[1] + p1.y * sz1.x + p1.x;
                hiz[out_idx] = farthest;
                if (track_near) hiz[pc.nearest_offset + out_idx] = closest;
                uint l1 = gtid.y * 8u + gtid.x;
                sFar1[l1] = farthest;
                if (track_near) sNear1[l1] = closest;
            }
        }
    }

    // --- Level 2 (4x4 threads/WG) ---
    uint2 sz2 = max((sz1 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 3u) {
        GroupMemoryBarrierWithGroupSync();
        if (gtid.x < 4u && gtid.y < 4u) {
            uint2 p2 = gid.xy * 4u + gtid.xy;
            if (p2.x < sz2.x && p2.y < sz2.y) {
                uint2 lim = min(uint2(7u, 7u), sz1 - 1u - gid.xy * 8u);
                uint2 c00 = min(gtid.xy * 2u, lim);
                uint2 c10 = min(gtid.xy * 2u + uint2(1u, 0u), lim);
                uint2 c01 = min(gtid.xy * 2u + uint2(0u, 1u), lim);
                uint2 c11 = min(gtid.xy * 2u + uint2(1u, 1u), lim);
                uint i00 = c00.y * 8u + c00.x, i10 = c10.y * 8u + c10.x;
                uint i01 = c01.y * 8u + c01.x, i11 = c11.y * 8u + c11.x;
                float farthest = min(min(sFar1[i00], sFar1[i10]), min(sFar1[i01], sFar1[i11]));
                float closest = track_near ? max(max(sNear1[i00], sNear1[i10]), max(sNear1[i01], sNear1[i11])) : 0.0;
                uint out_idx = pc.dst_offsets[2] + p2.y * sz2.x + p2.x;
                hiz[out_idx] = farthest;
                if (track_near) hiz[pc.nearest_offset + out_idx] = closest;
                uint l2 = gtid.y * 4u + gtid.x;
                sFar0[l2] = farthest;
                if (track_near) sNear0[l2] = closest;
            }
        }
    }

    // --- Level 3 (2x2 threads/WG) ---
    uint2 sz3 = max((sz2 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 4u) {
        GroupMemoryBarrierWithGroupSync();
        if (gtid.x < 2u && gtid.y < 2u) {
            uint2 p3 = gid.xy * 2u + gtid.xy;
            if (p3.x < sz3.x && p3.y < sz3.y) {
                uint2 lim = min(uint2(3u, 3u), sz2 - 1u - gid.xy * 4u);
                uint2 c00 = min(gtid.xy * 2u, lim);
                uint2 c10 = min(gtid.xy * 2u + uint2(1u, 0u), lim);
                uint2 c01 = min(gtid.xy * 2u + uint2(0u, 1u), lim);
                uint2 c11 = min(gtid.xy * 2u + uint2(1u, 1u), lim);
                uint i00 = c00.y * 4u + c00.x, i10 = c10.y * 4u + c10.x;
                uint i01 = c01.y * 4u + c01.x, i11 = c11.y * 4u + c11.x;
                float farthest = min(min(sFar0[i00], sFar0[i10]), min(sFar0[i01], sFar0[i11]));
                float closest = track_near ? max(max(sNear0[i00], sNear0[i10]), max(sNear0[i01], sNear0[i11])) : 0.0;
                uint out_idx = pc.dst_offsets[3] + p3.y * sz3.x + p3.x;
                hiz[out_idx] = farthest;
                if (track_near) hiz[pc.nearest_offset + out_idx] = closest;
                uint l3 = gtid.y * 2u + gtid.x;
                sFar1[l3] = farthest;
                if (track_near) sNear1[l3] = closest;
            }
        }
    }

    // --- Level 4 (1x1 thread/WG) ---
    uint2 sz4 = max((sz3 + 1u) / 2u, uint2(1u, 1u));
    if (pc.mip_count >= 5u) {
        GroupMemoryBarrierWithGroupSync();
        if (gtid.x == 0u && gtid.y == 0u) {
            uint2 p4 = gid.xy;
            if (p4.x < sz4.x && p4.y < sz4.y) {
                uint2 lim = min(uint2(1u, 1u), sz3 - 1u - gid.xy * 2u);
                uint i00 = 0u;
                uint i10 = lim.x;
                uint i01 = lim.y * 2u;
                uint i11 = lim.y * 2u + lim.x;
                float farthest = min(min(sFar1[i00], sFar1[i10]), min(sFar1[i01], sFar1[i11]));
                float closest = track_near ? max(max(sNear1[i00], sNear1[i10]), max(sNear1[i01], sNear1[i11])) : 0.0;
                uint out_idx = pc.dst_offsets[4] + p4.y * sz4.x + p4.x;
                hiz[out_idx] = farthest;
                if (track_near) hiz[pc.nearest_offset + out_idx] = closest;
            }
        }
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
