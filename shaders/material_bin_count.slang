// Official UE 5.7+ Per-Pixel Material Shading Binning — Pass 1: `SHADING_BIN_COUNT`
// (`material_bin_count.slang`, ported from `NaniteShadeBinning.usf::ShadingBinBuildCS` + `FCountPixelsTask`).
// - Dispatched `[ceil(W/8), ceil(H/8), 1]` × `[numthreads(64, 1, 1)]` using 2D Morton Z-Order (`decodeMorton2D`).
// - Clears Sky (`vis64 == 0`) GBuffer outputs immediately so Sky pixels NEVER enter shading bins!
// - Counts EXACT pixels per Shading Bin (`0..5`) via UE Wave Scalarization (<= 6 atomics per wave!).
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
    // Official UE `ZOrder2D` Morton walk inside each 8×8 tile for L1 VisBuffer & texture locality!
    uint2 local_px = decodeMorton2D(gtid.x);
    uint2 px = groupID.xy * 8u + local_px;
    bool in_bounds = (px.x < pc.width) && (px.y < pc.height);

    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;

    bool has_pixel = false;
    uint bin = 0u;
    if (in_bounds) {
        uint64_t v = ((uint64_t*)vf.vis64_bda)[px.y * pc.width + px.x];
        if (v == 0ull) {
            gStorageImages[pc.out_albedo_u][px] = float4(0.0, 0.0, 0.0, 0.0);
            gStorageImages[pc.out_normal_u][px] = float4(0.0, 0.0, 0.0, 0.0);
            gStorageImages[pc.out_pos_u][px]    = float4(0.0, 0.0, 0.0, 0.0);
            gStorageImages[pc.out_motion_u][px] = float4(0.0, 0.0, 0.0, 0.0);
        } else {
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

    // Official UE `BinScalarization` wave-coalesced pixel count (`FCountPixelsTask`)!
    GpuShadingBinMeta* meta = (GpuShadingBinMeta*)vf.mat_bin_meta_bda;
    bool pending = has_pixel;
    while (WaveActiveAnyTrue(pending)) {
        if (pending) {
            uint uniform_bin = WaveReadLaneFirst(bin);
            if (bin == uniform_bin) {
                uint wave_cnt = WaveActiveCountBits(true);
                if (WaveIsFirstLane()) {
                    uint dummy;
                    InterlockedAdd(meta[uniform_bin].pixel_count, wave_cnt, dummy);
                }
                pending = false;
            }
        }
    }
}
