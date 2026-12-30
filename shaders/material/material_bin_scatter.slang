// Official UE 5.7+ Per-Pixel Material Shading Binning — Pass 3: `SHADING_BIN_SCATTER`
// (`material_bin_scatter.slang`, ported from `NaniteShadeBinning.usf::ShadingBinBuildCS` + `FScatterPixelsTask`).
// - Reads cached 4-bit per-pixel `ShadingMask` (`8 uints / 8×8 tile = 0.5 B/px`) in ONE coalesced
//   shared-memory burst: ZERO `vis64_buf`, ZERO `instances_buf`, ZERO `materials_buf` BDA chases!
// - Wave-scalarizes `InterlockedAdd(meta[uniform_bin].scatter_cursor, wave_cnt, base)`.
// - Packs exact pixel coordinate `(px.y << 16) | px.x` into `mat_pixel_list[range_start + base + lane_off]`!
import core.common;

struct MaterialBinScatterPush {
    uint64_t vis_frame_bda;
    uint width;
    uint height;
    uint max_shaded_pixels;
    uint tiles_x;
};

[[vk::push_constant]] ConstantBuffer<MaterialBinScatterPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;

    // Zero-LDS, zero-barrier 8-lane wave broadcast (1 coalesced load per 8 pixels!).
    uint word = 0u;
    if ((gtid.x & 7u) == 0u) {
        uint tile_idx = groupID.y * pc.tiles_x + groupID.x;
        word = ((uint*)vf.shading_mask_bda)[tile_idx * 8u + (gtid.x >> 3u)];
    }
    word = WaveReadLaneAt(word, WaveGetLaneIndex() & ~7u);

    uint2 local_px = decodeMorton2D(gtid.x);
    uint2 px = groupID.xy * 8u + local_px;

    uint bin = shadingBin(word >> ((gtid.x & 7u) * 4u));
    bool has_pixel = (bin < MATERIAL_BIN_COUNT) && (px.x < pc.width) && (px.y < pc.height);

    GpuShadingBinMeta* meta = (GpuShadingBinMeta*)vf.mat_bin_meta_bda;
    uint* pixel_list = (uint*)vf.mat_pixel_list_bda;
    uint packed_px = (px.y << 16u) | (px.x & 0xFFFFu);

    // Official UE `BinScalarization` wave-coalesced pixel scatter (`FScatterPixelsTask`)!
    bool pending = has_pixel;
    while (WaveActiveAnyTrue(pending)) {
        if (pending) {
            uint uniform_bin = WaveReadLaneFirst(bin);
            if (bin == uniform_bin) {
                uint w_cnt = WaveActiveCountBits(true);
                uint w_off = WavePrefixCountBits(true);
                uint base = 0u;
                if (WaveIsFirstLane()) {
                    InterlockedAdd(meta[uniform_bin].scatter_cursor, w_cnt, base);
                }
                base = WaveReadLaneFirst(base);
                uint limit = meta[uniform_bin].pixel_count;
                uint local_slot = base + w_off;
                if (local_slot < limit) {
                    uint dst = meta[uniform_bin].range_start + local_slot;
                    if (dst < pc.max_shaded_pixels) {
                        pixel_list[dst] = packed_px;
                    }
                }
                pending = false;
            }
        }
    }
}
