// Stage 3B Fragment: Exact 3D Amanatides-Woo DDA Ray-Marcher inside `4×4×4` 64-Bit Sparse Voxel Bricks!
// (`brick_frag.slang`, inspired by UE 5.7 Nanite Foliage Voxels + `render_lab/shaders/geometry/brick_trace.slang`).
// - Runs stochastic `coversLodDither` for zero-pop triangle<->voxel cross-fade
// - Traces exact pixel ray in brick `[0..4]^3` space (max 12 steps), indexes `GpuVoxelCell` in O(1) via
//   hardware `countbits(word & (flag - 1u))`, shades with smooth baked foliage normals & 26-neighbor AO,
//   and writes exact Reverse-Z `SV_DepthLessEqual` + all 5 GBuffer targets!
import common;

struct BrickMeshPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t materials_bda;
    uint64_t skin_mats_bda;
    uint64_t visible_bricks_bda;
    uint64_t cluster_args_bda;
    uint count_word_idx;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<BrickMeshPush> pc;

struct BrickFragIn {
    float4 fragCoord : SV_Position;
    [[vk::location(0)]] nointerpolation float4 grid_eye_size : LOC0;
    [[vk::location(1)]] nointerpolation float3 ray_x : LOC1;
    [[vk::location(2)]] nointerpolation float3 ray_y : LOC2;
    [[vk::location(3)]] nointerpolation float3 ray_center : LOC3;
    [[vk::location(4)]] nointerpolation uint4 occ_bounds_off : LOC4;
    [[vk::location(5)]] nointerpolation uint4 ids_fade : LOC5;
    [[vk::location(6)]] nointerpolation float4 depth_row : LOC6;
    [[vk::location(7)]] nointerpolation float4 w_row : LOC7;
    [[vk::location(8)]] nointerpolation uint2 cells_bda_u2 : LOC8;
    [[vk::location(9)]] nointerpolation float4 tint : LOC9;
    [[vk::location(10)]] nointerpolation float4 model_col0 : LOC10;
    [[vk::location(11)]] nointerpolation float4 model_col1 : LOC11;
    [[vk::location(12)]] nointerpolation float4 model_col2 : LOC12;
};

struct BrickFragOut {
    uint2 visibility : SV_Target0;
    float4 gbuf_albedo : SV_Target1;
    float4 gbuf_normal : SV_Target2;
    float4 gbuf_pos_met : SV_Target3;
    float2 motion : SV_Target4;
    float depth : SV_DepthLessEqual;
};

int minAxis3(float3 v) {
    return (v.x <= v.y && v.x <= v.z) ? 0 : ((v.y <= v.z) ? 1 : 2);
}

float3 unpackSnorm8x4Normal(uint p) {
    int ix = (int(p << 24u)) >> 24;
    int iy = (int(p << 16u)) >> 24;
    int iz = (int(p << 8u))  >> 24;
    return normalize(float3(float(ix), float(iy), float(iz)) / 127.0 + float3(0.0, 1e-4, 0.0));
}

[shader("fragment")]
BrickFragOut fs_main(BrickFragIn inp) {
    uint2 pixel = uint2(inp.fragCoord.xy);
    uint inst_idx = inp.ids_fade.x;
    uint packed_fade = inp.ids_fade.z;
    if (packed_fade != 0xFFFF0000u && !coversLodDither(pixel, packed_fade, inst_idx)) {
        discard;
    }

    // Reconstruct pixel ray in `[0..4]^3` brick local grid space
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
    bool hit = false;
    uint hit_rank = 0u;

    // 3D Amanatides-Woo DDA across at most 12 planes inside a 4×4×4 brick!
    for (int step_i = 0; step_i < 12; ++step_i) {
        uint bit = uint(cell.x + 4 * cell.y + 16 * cell.z);
        uint word = (bit < 32u) ? occ_lo : occ_hi;
        uint flag = 1u << (bit & 31u);
        int exit_axis = minAxis3(next_t);
        float exit_t = next_t[exit_axis];
        if ((word & flag) != 0u && exit_t >= t) {
            hit_rank = countbits(word & (flag - 1u)) + ((bit >= 32u) ? countbits(occ_lo) : 0u);
            hit = true;
            break;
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

    // Fetch exact `GpuVoxelCell` via O(1) hardware `countbits` rank!
    uint64_t cells_bda = uint64_t(inp.cells_bda_u2.x) | (uint64_t(inp.cells_bda_u2.y) << 32ull);
    GpuVoxelCell vc = ((GpuVoxelCell*)cells_bda)[inp.occ_bounds_off.w + hit_rank];

    // Reconstruct camera-relative world position & smooth baked foliage world normal
    float3 world_pos = inp.model_col0.xyz * hit_grid.x
                     + inp.model_col1.xyz * hit_grid.y
                     + inp.model_col2.xyz * hit_grid.z
                     + float3(inp.model_col0.w, inp.model_col1.w, inp.model_col2.w);
    float3 local_n = unpackSnorm8x4Normal(vc.packed_normal);
    float3 world_n = normalize(
        inp.model_col0.xyz * local_n.x
        + inp.model_col1.xyz * local_n.y
        + inp.model_col2.xyz * local_n.z
    );

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuMaterial mat = ((GpuMaterial*)pc.materials_bda)[inp.ids_fade.y];

    float ao = clamp(vc.uv_ao_cls.x, 0.24, 1.0);
    float cls = saturate(vc.uv_ao_cls.y);
    float3 abs_wp = world_pos + cam.camera_world_pos.xyz;
    float2 cell_xz = floor(abs_wp.xz * 0.045);
    float var_h = frac(sin(dot(cell_xz, float2(127.1, 311.7))) * 43758.5453);
    float var_n = 0.82 + 0.26 * var_h;
    float3 bark_c = float3(0.14, 0.095, 0.06);
    float3 pine_c = mat.base_color.rgb * inp.tint.rgb * 0.86;
    float3 frost_c = lerp(pine_c * 1.18, float3(0.54, 0.62, 0.70), 0.44);
    float3 col = (cls < 0.25) ? bark_c : lerp(pine_c, frost_c, smoothstep(0.76, 0.99, cls));
    float3 albedo = col * ao * var_n;
    float roughness = lerp(0.82, 0.52, smoothstep(0.76, 0.99, cls));

    // Exact unjittered NDC motion vector for rock-steady TAA!
    float4 cur_c = mul(cam.view_proj, float4(world_pos, 1.0));
    float4 prev_c = mul(cam.prev_view_proj, float4(world_pos, 1.0));
    float2 cur_ndc = cur_c.xy / max(abs(cur_c.w), 1e-5) + cam.jitter_and_flags.xy;
    float2 prev_ndc = prev_c.xy / max(abs(prev_c.w), 1e-5);
    float2 vel = (cur_ndc - prev_ndc) * 0.5;

    BrickFragOut o;
    o.visibility = uint2(inst_idx + 1u, 0x80000000u | (inp.occ_bounds_off.w + hit_rank));
    o.gbuf_albedo = float4(albedo, (float(SHADING_FOLIAGE) + 0.1) / 8.0);
    o.gbuf_normal = float4(world_n, roughness);
    o.gbuf_pos_met = float4(world_pos, 0.0);
    o.motion = vel;
    o.depth = min(inp.fragCoord.z, hit_depth);
    return o;
}
