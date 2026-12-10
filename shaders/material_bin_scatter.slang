// Official UE 5.7+ Per-Pixel Material Shading Binning — Pass 3: `SHADING_BIN_SCATTER`
// (`material_bin_scatter.slang`, ported from `NaniteShadeBinning.usf::ShadingBinBuildCS` + `FScatterPixelsTask`).
// - Walks `vis64_buf` in exact 2D Morton Z-Order (`decodeMorton2D`) for L1 spatial locality.
// - Wave-scalarizes `InterlockedAdd(meta[uniform_bin].scatter_cursor, wave_cnt, base)`.
// - Packs exact pixel coordinate `(px.y << 16) | px.x` into `mat_pixel_list[range_start + base + lane_off]`!
import common;

struct MaterialBinPush {
    uint64_t vis_frame_bda;
    uint width;
    uint height;
    uint max_shaded_pixels;
    uint out_albedo_u;
    uint out_normal_u;
    uint out_pos_u;
    uint out_motion_u;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<MaterialBinPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    uint2 local_px = decodeMorton2D(gtid.x);
    uint2 px = groupID.xy * 8u + local_px;
    bool in_bounds = (px.x < pc.width) && (px.y < pc.height);

    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;

    bool has_pixel = false;
    uint bin = 0u;
    if (in_bounds) {
        uint64_t v = ((uint64_t*)vf.vis64_bda)[px.y * pc.width + px.x];
        if (v != 0ull) {
            uint vis_id = uint(v & 0xFFFFFFFFull);
            uint kind = vis_id >> 30u;
            bin = SHADING_EMITTER;
            if (kind != VIS_KIND_OUTLINE) {
                uint inst_idx = decodeInstanceFromVis(vf, vis_id);
                GpuDrawInstance inst = ((GpuDrawInstance*)vf.instances_bda)[inst_idx];
                GpuMaterial mat = ((GpuMaterial*)vf.materials_bda)[inst.material_idx];
                bin = min(uint(round(mat.pbr_params.w)), MATERIAL_BIN_COUNT - 1u);
            }
            has_pixel = true;
        }
    }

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
