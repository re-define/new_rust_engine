// Official UE 5.7+ Per-Pixel Material Shading Binning — Pass 2: `SHADING_BIN_RESERVE`
// (`material_bin_reserve.slang`, ported from `NaniteShadeBinning.usf::ShadingBinReserveCS`).
// Dispatched as 1 workgroup (`[numthreads(64, 1, 1)]`):
// - Computes exclusive prefix sum over `meta[0..5].pixel_count` -> allocates contiguous slice
//   `[range_start, range_start + pixel_count)` inside flat `mat_pixel_list[]` (`uint[W*H]`)!
// - Resets `scatter_cursor = 0` for `material_bin_scatter`.
// - Writes exact `VkDispatchIndirectCommand(ceil(pixel_count / 64), 1, 1)` into `mat_args[bin]`!
// - Exports total shaded pixels (`args[60]`) and per-bin pixel counts (`args[76..81]`) for telemetry!
import common;

struct MaterialReservePush {
    uint64_t vis_frame_bda;
    uint max_shaded_pixels;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<MaterialReservePush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 gtid : SV_GroupThreadID) {
    if (gtid.x != 0u) return;

    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;
    GpuShadingBinMeta* meta = (GpuShadingBinMeta*)vf.mat_bin_meta_bda;
    uint* mat_args = (uint*)vf.mat_args_bda;
    uint* c_args = (uint*)vf.cluster_args_bda;

    uint cursor = 0u;
    [unroll]
    for (uint b = 0u; b < MATERIAL_BIN_COUNT; ++b) {
        uint raw_cnt = meta[b].pixel_count;
        uint clamped_cnt = min(raw_cnt, (pc.max_shaded_pixels > cursor) ? (pc.max_shaded_pixels - cursor) : 0u);
        meta[b].pixel_count = clamped_cnt;
        meta[b].range_start = cursor;
        meta[b].scatter_cursor = 0u;
        meta[b]._pad0 = 0u;

        // Exact 1D compute indirect dispatch: 64 active pixels per workgroup (100% SIMD occupancy!)
        mat_args[b * 4u + 0u] = (clamped_cnt + 63u) / 64u;
        mat_args[b * 4u + 1u] = (clamped_cnt > 0u) ? 1u : 0u;
        mat_args[b * 4u + 2u] = (clamped_cnt > 0u) ? 1u : 0u;
        mat_args[b * 4u + 3u] = clamped_cnt;

        if (vf.cluster_args_bda != 0) {
            c_args[76u + b] = clamped_cnt;
        }
        cursor += clamped_cnt;
    }

    if (vf.cluster_args_bda != 0) {
        c_args[60] = cursor; // Total exact shaded pixels across all 6 bins!
    }
}
