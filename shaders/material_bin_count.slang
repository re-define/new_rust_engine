// Official UE 5.7+ Per-Pixel Material Shading Binning — Pass 1: `SHADING_BIN_COUNT`
// (`material_bin_count.slang`, ported from `NaniteShadeBinning.usf::ShadingBinBuildCS` + `FCountPixelsTask`).
// - Dispatched `[ceil(W/8), ceil(H/8), 1]` × `[numthreads(64, 1, 1)]` using 2D Morton Z-Order (`decodeMorton2D`).
// - Clears Sky (`vis64 == 0`) slim GBuffer outputs immediately (`GBuf_Normal.w = -1.0` sky sentinel!).
// - Packs 4-bit per-pixel ShadingMask (`8 uints / 8×8 tile = 0.5 B/px`) into `vf.shading_mask_bda`
//   so Pass 3 (`material_bin_scatter.slang`) runs in O(1) with ZERO VisBuffer/Instance/Material BDA chases!
// - One atomic per distinct dispatch class in the wave, including extended PBR.
import common;
#include "raster_work.slang"

struct MaterialBinPush {
    uint64_t vis_frame_bda;
    uint width;
    uint height;
    uint max_shaded_pixels;
    uint out_albedo_u;
    uint out_normal_u;
    uint out_motion_u;
    uint tiles_x;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<MaterialBinPush> pc;

groupshared uint sTileBins[8]; // 64 pixels × 4 bits = 8 uint32 words per 8×8 tile

void classify<let AUDIT : bool>(uint3 groupID, uint3 gtid) {
    if (gtid.x < 8u) sTileBins[gtid.x] = 0u;
    GroupMemoryBarrierWithGroupSync();

    // Official UE `ZOrder2D` Morton walk inside each 8×8 tile for L1 VisBuffer & texture locality!
    uint2 local_px = decodeMorton2D(gtid.x);
    uint2 px = groupID.xy * 8u + local_px;
    bool in_bounds = (px.x < pc.width) && (px.y < pc.height);

    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;

    bool has_pixel = false;
    uint bin = 15u; // 0xF = Sky / out-of-bounds sentinel
    bool casts = false;
    if (in_bounds) {
        uint64_t v = ((uint64_t*)vf.vis64_bda)[px.y * pc.width + px.x];
        if (v == 0ull) {
            gStorageImages[pc.out_albedo_u][px] = float4(0.0, 0.0, 0.0, 0.0);
            gStorageImages[pc.out_normal_u][px] = float4(0.0, 0.0, 0.0, -1.0); // Sky sentinel
            gStorageImages[pc.out_motion_u][px] = float4(0.0, 0.0, 0.0, 0.0);
        } else {
            uint vis_id = uint(v & 0xFFFFFFFFull);
            uint inst_idx;
            uint part_slot;
            decodeVisInstanceAndPart(vf, vis_id, inst_idx, part_slot);
            GpuDrawInstance inst = ((GpuDrawInstance*)vf.instances_bda)[inst_idx];
            casts=(instFlags(inst)&(INST_FLAG_CAST_SHADOW_NEAR|INST_FLAG_CAST_SHADOW_FAR))!=0;
            uint mat_idx = instMaterialIdx(inst);
            if (part_slot != ASSEMBLY_PART_NONE) {
                GpuCamera cam = *(GpuCamera*)vf.camera_bda;
                if (cam.assembly_transforms_bda != 0) {
                    mat_idx = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[part_slot].part_material_idx;
                }
            }
            GpuMaterial mat = ((GpuMaterial*)vf.materials_bda)[mat_idx];
            bin = min(uint(round(mat.pbr_params.w)), MATERIAL_MODEL_COUNT - 1u);
            // Only the extended path needs the interpreter, cutout graph,
            // indexed palette and joint coverage machinery.
            if (bin==SHADING_PBR && (mat.program!=0 || mat.pbr_params.z>0 ||
                (mat.extra_slots.w&(MAT_FLAG_COVERAGE_PAIR|MAT_FLAG_UV_LUT))!=0))
                bin=MATERIAL_PBR_EXTENDED;
            if (AUDIT) {
                if ((mat.extra_slots.w & MAT_FLAG_BASE_SCALE)!=0)
                    auditSum(vf.feedback_bda,FB_AUDIT_BASE_SCALE,1);
                if (mat.program!=0) {
                    auditSum(vf.feedback_bda,FB_AUDIT_VM_PIXELS,1);
                    auditSum(vf.feedback_bda,FB_AUDIT_VM_OPS,((uint*)mat.program)[0]);
                    auditSum(vf.feedback_bda,FB_AUDIT_VM_MAPS,countbits(mat.texture_mask&7u));
                    // Keep the full address without requiring shaderSubgroupExtendedTypes.
                    uint2 address = uint2(uint(mat.program), uint(mat.program >> 32u));
                    uint n=0;
                    bool pendingProgram=true;
                    while (WaveActiveAnyTrue(pendingProgram)) {
                        if (pendingProgram)
                            pendingProgram=any(address != WaveReadLaneFirst(address));
                        ++n;
                    }
                    if (WaveIsFirstLane()) {
                        InterlockedAdd(((uint*)vf.feedback_bda)[FB_AUDIT_VM_WAVES],1);
                        InterlockedAdd(((uint*)vf.feedback_bda)[FB_AUDIT_VM_PROGRAMS],n);
                    }
                }
            }
            has_pixel = true;
        }
    }

    // Publish shading and cast-shadow bits in the same eight words.
    InterlockedOr(sTileBins[gtid.x >> 3u], shadingClass(bin,casts) << ((gtid.x & 7u) * 4u));
    GroupMemoryBarrierWithGroupSync();
    if (gtid.x < 8u && vf.shading_mask_bda != 0) {
        uint tile_idx = groupID.y * pc.tiles_x + groupID.x;
        ((uint*)vf.shading_mask_bda)[tile_idx * 8u + gtid.x] = sTileBins[gtid.x];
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

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    classify<false>(groupID,gtid);
}
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_audit(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID) {
    classify<true>(groupID,gtid);
}
