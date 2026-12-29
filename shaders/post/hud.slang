// Ordered straight-alpha graphics composited in display space after all history writes.
import core.common;
#include "sampling/dispatch_queue.slang"
#include "hud_structs.slang"

struct HudPush {
    uint64_t primitives;
    uint64_t tiles;
    uint64_t indices;
    uint ldr_slot;
    uint width;
    uint height;
    uint tile_count;
};

[[vk::push_constant]] ConstantBuffer<HudPush> pc;

bool covers(GpuHudPrimitive p, uint2 pixel) {
    if (pixel.x < p.x || pixel.y < p.y) return false;
    uint2 local = pixel - uint2(p.x, p.y);
    if (local.x >= p.width || local.y >= p.height) return false;
    if (p.glyph_scale == 0u) return true;
    uint2 cell = local / p.glyph_scale;
    uint bit = cell.y * 5u + cell.x;
    uint mask = bit < 32u ? p.mask_lo : p.mask_hi;
    return (mask & (1u << (bit & 31u))) != 0u;
}

[shader("compute")]
[numthreads(HUD_TILE_SIZE, HUD_TILE_SIZE, 1)]
void cs_main(uint3 group : SV_GroupID, uint3 lane : SV_GroupThreadID) {
    uint tile_id = linearGroup(group);
    if (tile_id >= pc.tile_count) return;
    GpuHudTile tile = ((GpuHudTile*)pc.tiles)[tile_id];
    uint2 pixel = uint2(tile.x, tile.y) + lane.xy;
    if (pixel.x >= pc.width || pixel.y >= pc.height) return;

    float4 color = gStorageImages[pc.ldr_slot][pixel];
    bool touched = false;
    for (uint i = 0; i < tile.count; ++i) {
        uint index = ((uint*)pc.indices)[tile.first + i];
        GpuHudPrimitive p = ((GpuHudPrimitive*)pc.primitives)[index];
        if (!covers(p, pixel)) continue;
        float4 src = float4(uint4(p.rgba, p.rgba >> 8u, p.rgba >> 16u, p.rgba >> 24u) & 255u) / 255.0;
        color.rgb = lerp(color.rgb, src.rgb, src.a);
        color.a += (1.0 - color.a) * src.a;
        touched = true;
    }
    if (touched) gStorageImages[pc.ldr_slot][pixel] = color;
}
