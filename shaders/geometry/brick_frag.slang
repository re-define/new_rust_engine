// Stage 3B Fragment (HW Large Depth-Bucketed Bricks): Decoupled UE 5.7+ `ReverseBrickBits` DDA!
// (`brick_frag.slang`)
import core.common;

struct BrickMeshPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t skin_mats_bda;
    uint64_t visible_bricks_bda;
    uint64_t vis64_bda;
    uint64_t cluster_args_bda;
    uint count_word_idx;
    uint pass_bit;
};

[[vk::push_constant]] ConstantBuffer<BrickMeshPush> pc;

struct BrickFragIn {
    float4 fragCoord : SV_Position;
    [[vk::location(0)]] nointerpolation float3 grid_eye : LOC0;
    [[vk::location(1)]] nointerpolation float3 ray_x : LOC1;
    [[vk::location(2)]] nointerpolation float3 ray_y : LOC2;
    [[vk::location(3)]] nointerpolation float3 ray_center : LOC3;
    [[vk::location(4)]] nointerpolation uint4 rev_occ_bounds_vis : LOC4;
    [[vk::location(5)]] nointerpolation float4 depth_row : LOC5;
    [[vk::location(6)]] nointerpolation float4 w_row : LOC6;
};

struct BrickDepthOut {
    float depth : SV_DepthLessEqual;
};

[shader("fragment")]
BrickDepthOut fs_main(BrickFragIn inp) {
    uint2 pixel = uint2(inp.fragCoord.xy);
    if (!hlodCovers(inp.rev_occ_bounds_vis.z >> 16u, pixel)) discard;
    float3 origin = inp.grid_eye;
    float3 dir = normalize(inp.ray_center + float(pixel.x) * inp.ray_x + float(pixel.y) * inp.ray_y);
    uint64_t rev64 = uint64_t(inp.rev_occ_bounds_vis.x) | (uint64_t(inp.rev_occ_bounds_vis.y) << 32ull);

    uint hit_bit;
    float hit_mid_t;
    if (!traceVoxelBrickDda<true>(origin, dir, inp.rev_occ_bounds_vis.z & 0xFFFFu, rev64, hit_bit, hit_mid_t)) {
        discard;
    }

    float4 hit_grid = float4(origin + dir * hit_mid_t, 1.0);
    float hit_w = dot(inp.w_row, hit_grid);
    if (hit_w <= 0.05) discard;
    float hit_depth = dot(inp.depth_row, hit_grid) / hit_w;
    if (!(hit_depth > 0.0 && hit_depth <= 1.0)) discard;

    uint2 scr = ((GpuCamera*)pc.camera_bda)->screen_and_counts.xy;
    if (pixel.x < scr.x && pixel.y < scr.y) {
        uint vis_id = inp.rev_occ_bounds_vis.w + occupiedRank(inp.rev_occ_bounds_vis.x, inp.rev_occ_bounds_vis.y, hit_bit);
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        writeBrickHit(pc.camera_bda, vis64, pixel.y * scr.x + pixel.x,
                      (uint4*)pc.visible_bricks_bda, hit_depth, vis_id);
    }

    BrickDepthOut o;
    o.depth = min(inp.fragCoord.z, hit_depth);
    return o;
}
