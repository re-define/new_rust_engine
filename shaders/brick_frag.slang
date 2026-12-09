// Stage 3B Fragment (HW Large Bricks): Decoupled UE 5.7 Visibility-Buffer-Only 3D DDA Tracer!
// (`brick_frag.slang`)
// - ZERO material evaluation! ZERO GBuffer writes! ZERO texture reads!
// - Traces exact pixel ray through 64-bit occupancy bitmask (Amanatides-Woo DDA, <=12 steps),
//   evaluates UE 5.7 stochastic volumetric `opacity_u8` density preservation on multi-level voxels,
//   writes conservative `SV_DepthLessEqual`, and atomically writes `vis64_buf[px]`!
import common;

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
    [[vk::location(0)]] nointerpolation float4 grid_eye_size : LOC0;
    [[vk::location(1)]] nointerpolation float3 ray_x : LOC1;
    [[vk::location(2)]] nointerpolation float3 ray_y : LOC2;
    [[vk::location(3)]] nointerpolation float3 ray_center : LOC3;
    [[vk::location(4)]] nointerpolation uint4 occ_bounds_off : LOC4;
    [[vk::location(5)]] nointerpolation uint4 vis_ids : LOC5;
    [[vk::location(6)]] nointerpolation float4 depth_row : LOC6;
    [[vk::location(7)]] nointerpolation float4 w_row : LOC7;
    [[vk::location(8)]] nointerpolation uint2 cells_bda_u2 : LOC8;
};

struct BrickDepthOut {
    float depth : SV_DepthLessEqual;
};

int minAxis3(float3 v) {
    return (v.x <= v.y && v.x <= v.z) ? 0 : ((v.y <= v.z) ? 1 : 2);
}

[shader("fragment")]
BrickDepthOut fs_main(BrickFragIn inp) {
    uint2 pixel = uint2(inp.fragCoord.xy);
    uint inst_idx = inp.vis_ids.x;
    uint packed_fade = inp.vis_ids.y;
    if (packed_fade != 0xFFFF0000u && !coversLodDither(pixel, packed_fade, inst_idx)) {
        discard;
    }

    float3 origin = inp.grid_eye_size.xyz;
    float3 dir = normalize(inp.ray_center + float(pixel.x) * inp.ray_x + float(pixel.y) * inp.ray_y);

    uint bounds = inp.occ_bounds_off.z;
    int3 lo = int3((uint3(bounds) >> uint3(0u, 2u, 4u)) & 3u);
    int3 hi = int3((uint3(bounds) >> uint3(6u, 8u, 10u)) & 3u) + 1;

    float3 inv = float3(0.0);
    [unroll]
    for (int a = 0; a < 3; ++a) {
        if (abs(dir[a]) < 1e-8 && (origin[a] < float(lo[a]) || origin[a] >= float(hi[a]))) discard;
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
    float t = enter[axis];
    float t_end = min(leave.x, min(leave.y, leave.z));
    if (t_end <= max(t, 0.0)) discard;

    t = max(t, 0.0);
    int3 step_dir = int3(sign(dir));
    int3 cell = clamp(int3(floor(origin + dir * t + float3(step_dir) * 0.0001)), lo, hi - 1);
    float3 next_t = (float3(cell) + select(step_dir > int3(0, 0, 0), float3(1.0), float3(0.0)) - origin) * inv;
    [unroll]
    for (int a = 0; a < 3; ++a) {
        if (abs(dir[a]) < 1e-8) next_t[a] = 1e30;
    }

    uint occ_lo = inp.occ_bounds_off.x;
    uint occ_hi = inp.occ_bounds_off.y;
    uint64_t cells_bda = uint64_t(inp.cells_bda_u2.x) | (uint64_t(inp.cells_bda_u2.y) << 32ull);
    GpuVoxelCell* cells = (GpuVoxelCell*)cells_bda;

    bool hit = false;
    uint hit_bit = 0u;
    uint px_hash = hashPixelLod(pixel, inst_idx ^ 0x4B1Du);

    for (int step_i = 0; step_i < 12; ++step_i) {
        uint bit = uint(cell.x + 4 * cell.y + 16 * cell.z);
        uint word = (bit < 32u) ? occ_lo : occ_hi;
        uint flag = 1u << (bit & 31u);
        int exit_axis = minAxis3(next_t);
        float exit_t = next_t[exit_axis];
        if ((word & flag) != 0u && exit_t >= t) {
            uint rank = countbits(word & (flag - 1u)) + ((bit >= 32u) ? countbits(occ_lo) : 0u);
            float op = unpackVoxelOpacity(cells[inp.occ_bounds_off.w + rank].exposed_mask);
            float rnd = float(((px_hash ^ (bit * 2654435761u)) >> 16u) & 0xFFFFu) / 65535.0;
            if (op >= 0.96 || rnd <= op) {
                hit_bit = bit;
                hit = true;
                break;
            }
        }
        if (exit_t >= t_end) break;
        cell[exit_axis] += step_dir[exit_axis];
        if (cell[exit_axis] < lo[exit_axis] || cell[exit_axis] >= hi[exit_axis]) break;
        next_t[exit_axis] += abs(inv[exit_axis]);
        t = exit_t;
    }

    if (!hit) discard;

    float4 hit_grid = float4(origin + dir * t, 1.0);
    float hit_w = dot(inp.w_row, hit_grid);
    if (hit_w <= 0.05) discard;
    float hit_depth = dot(inp.depth_row, hit_grid) / hit_w;
    if (!(hit_depth > 0.0 && hit_depth <= 1.0)) discard;

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    if (pixel.x < cam.screen_and_counts.x && pixel.y < cam.screen_and_counts.y) {
        uint vis_id = inp.vis_ids.z | (hit_bit & 63u);
        uint64_t* vis64 = (uint64_t*)pc.vis64_bda;
        InterlockedMax(vis64[pixel.y * cam.screen_and_counts.x + pixel.x], packVis64(hit_depth, vis_id));
    }

    BrickDepthOut o;
    o.depth = min(inp.fragCoord.z, hit_depth);
    return o;
}
