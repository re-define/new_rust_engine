// Reverse Z keeps minima for occlusion and maxima for visible-surface rays.
import common;

struct HiZPush {
    uint64_t hiz_bda;
    uint64_t camera_bda;
    uint64_t vis64_bda;
    uint src_width;
    uint src_height;
    uint src_offset;
    uint dst_offset;
    uint footer_offset;
    uint mode; // 0 = copy+downsample from VisBuffer64 high 32-bit depth, 1 = downsample from previous Hi-Z mip
    uint nearest_offset;
    uint _pad1;
};

[[vk::push_constant]] ConstantBuffer<HiZPush> pc;

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint2 src_sz = uint2(pc.src_width, pc.src_height);
    uint2 dst_sz = max((src_sz + 1u) / 2u, uint2(1u, 1u));
    uint2 xy = tid.xy;
    if (xy.x >= dst_sz.x || xy.y >= dst_sz.y) return;

    float* hiz = (float*)pc.hiz_bda;
    uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
    // In Reverse-Z (1.0 = near, 0.0 = infinity), the FURTHEST (most conservative occluder) depth is the MINIMUM!
    float farthest = 1.0;
    float closest = 0.0;

    [unroll]
    for (uint dy = 0u; dy < 2u; ++dy) {
        [unroll]
        for (uint dx = 0u; dx < 2u; ++dx) {
            uint2 s = min(xy * 2u + uint2(dx, dy), src_sz - 1u);
            uint source=s.y*pc.src_width+s.x;
            if(pc.mode==0u) {
                float z=asfloat(uint(vis64[source]>>32ull));
                farthest=min(farthest,z);
                closest=max(closest,z);
            } else {
                uint prev=pc.src_offset+source;
                farthest=min(farthest,hiz[prev]);
                if(pc.nearest_offset!=0)closest=max(closest,hiz[pc.nearest_offset+prev]);
            }
        }
    }

    uint index=pc.dst_offset+xy.y*dst_sz.x+xy.x;
    hiz[index]=farthest;
    if(pc.nearest_offset!=0)hiz[pc.nearest_offset+index]=closest;

    // Final 1×1 mip writes exact camera view_proj + world_pos + valid flag into footer for next pass/frame!
    if (dst_sz.x == 1u && dst_sz.y == 1u && xy.x == 0u && xy.y == 0u) {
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
        hiz[pc.footer_offset + 19u] = 1.0; // Hi-Z valid flag
    }
}
