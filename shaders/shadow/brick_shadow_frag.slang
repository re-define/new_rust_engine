// Stage 4B Fragment: Orthographic 3D `ReverseBrickBits` DDA Shadow Ray-Marcher (`brick_shadow_frag.slang`)!
import core.common;

struct BrickShadowIn {
    float4 fragCoord : SV_Position;
    [[vk::location(0)]] nointerpolation float3 orig_00 : LOC0;
    [[vk::location(1)]] nointerpolation float3 orig_x : LOC1;
    [[vk::location(2)]] nointerpolation float3 orig_y : LOC2;
    [[vk::location(3)]] nointerpolation float3 ray_dir : LOC3;
    [[vk::location(4)]] nointerpolation uint4 rev_occ_bounds : LOC4;
    [[vk::location(5)]] nointerpolation float4 depth_row : LOC5;
};

struct ShadowDepthOut {
    float depth : SV_DepthLessEqual;
};

float traceBrick(BrickShadowIn inp) {
    uint2 texel = uint2(inp.fragCoord.xy);
    float3 origin = inp.orig_00 + float(texel.x) * inp.orig_x + float(texel.y) * inp.orig_y;
    float3 dir = inp.ray_dir;
    uint64_t rev64 = uint64_t(inp.rev_occ_bounds.x) | (uint64_t(inp.rev_occ_bounds.y) << 32ull);

    uint hit_bit;
    float hit_mid_t;
    if (!traceVoxelBrickDda<false>(origin, dir, inp.rev_occ_bounds.z, rev64, hit_bit, hit_mid_t)) discard;

    float4 hit_grid = float4(origin + dir * hit_mid_t, 1.0);
    float hit_depth = dot(inp.depth_row, hit_grid);
    if (!(hit_depth > 0.0 && hit_depth <= 1.0)) discard;

    return min(inp.fragCoord.z, hit_depth);
}

[shader("fragment")]
ShadowDepthOut fs_main(BrickShadowIn inp) {
    ShadowDepthOut o;
    o.depth = traceBrick(inp);
    return o;
}

[[vk::push_constant]] ConstantBuffer<VsmRaster> raster;

[shader("fragment")]
void fs_vsm(BrickShadowIn inp) {
    uint index;
    if (!vsmResolveDirtyTexel(raster, inp.rev_occ_bounds.w, uint2(inp.fragCoord.xy), index)) return;
    // `traceBrick` returns `min(fragCoord.z, hit_depth)` (Reverse-Z: always <= front face `fragCoord.z`).
    // Skip the entire 12-step voxel DDA when the VSM physical texel already holds a closer occluder!
    uint max_key = vsmDepthKey(raster, inp.fragCoord.z);
    if (((uint*)raster.depth)[index] >= max_key) return;
    float depth = traceBrick(inp);
    writeVsmDepthAt(raster, index, depth);
}
