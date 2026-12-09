// UE 5.7-Style `8×8` Tile Material Shading Bin Classification (`material_classify.slang`).
// - Reads canonical 64-bit Visibility Buffer (`vis64_buf`), decodes each visible pixel's `MaterialBin`
//   (across ALL 4 geometry kinds: DAG Triangle, HW/SW `4×4×4` Voxel Brick, Traditional Mesh, Outline!)
// - Clears Sky (`vis64 == 0`) GBuffer outputs immediately so Sky pixels NEVER enter material shading!
// - Emits compact per-bin `8×8` tile lists + `VkDispatchIndirectCommand` (`mat_args[bin * 4]`) so
//   `material_resolve.slang` runs ONLY on tiles actually containing each Material Bin (ZERO overdraw!).
import common;

struct MaterialClassifyPush {
    uint64_t vis_frame_bda;
    uint width;
    uint height;
    uint max_tiles_per_bin;
    uint out_albedo_u;
    uint out_normal_u;
    uint out_pos_u;
    uint out_motion_u;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<MaterialClassifyPush> pc;

groupshared uint s_bin_mask;

uint decodeInstanceFromVis(GpuVisFrameDesc vf, uint vis_id) {
    uint kind = vis_id >> 30u;
    uint pass_bit = (vis_id >> 29u) & 1u;
    if (kind == VIS_KIND_DAG_TRI) {
        uint slot = (vis_id >> 7u) & 0x3FFFFFu;
        uint4 job = (pass_bit == 0u)
            ? ((uint4*)vf.vis_tri_p1_bda)[slot]
            : ((uint4*)vf.vis_tri_p2_bda)[slot];
        return job.x;
    } else if (kind == VIS_KIND_BRICK) {
        uint is_soft = (vis_id >> 28u) & 1u;
        if (is_soft != 0u) {
            uint soft_idx = (vis_id >> 6u) & 0x3FFFFFu;
            uint4 job = (pass_bit == 0u)
                ? ((uint4*)vf.soft_brick_p1_bda)[soft_idx]
                : ((uint4*)vf.soft_brick_p2_bda)[soft_idx];
            return job.x;
        } else {
            uint job_slot = (vis_id >> 9u) & 0x7FFFFu;
            uint4 job = (pass_bit == 0u)
                ? ((uint4*)vf.vis_brick_p1_bda)[job_slot]
                : ((uint4*)vf.vis_brick_p2_bda)[job_slot];
            return job.x;
        }
    } else if (kind == VIS_KIND_TRAD_TRI) {
        uint trad_slot = (vis_id >> 13u) & 0xFFFFu;
        return (pass_bit == 0u)
            ? ((uint*)vf.trad_vis_p1_bda)[trad_slot]
            : ((uint*)vf.trad_vis_p2_bda)[trad_slot];
    } else {
        return vis_id & 0x3FFFFFFFu;
    }
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 groupID : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 tid : SV_DispatchThreadID) {
    if (gtid.x == 0u && gtid.y == 0u) {
        s_bin_mask = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)pc.vis_frame_bda;

    if (tid.x < pc.width && tid.y < pc.height) {
        uint64_t v = ((uint64_t*)vf.vis64_bda)[tid.y * pc.width + tid.x];
        if (v == 0ull) {
            gStorageImages[pc.out_albedo_u][tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
            gStorageImages[pc.out_normal_u][tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
            gStorageImages[pc.out_pos_u][tid.xy]    = float4(0.0, 0.0, 0.0, 0.0);
            gStorageImages[pc.out_motion_u][tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
        } else {
            uint vis_id = uint(v & 0xFFFFFFFFull);
            uint kind = vis_id >> 30u;
            uint bin = SHADING_EMITTER;
            if (kind != VIS_KIND_OUTLINE) {
                uint inst_idx = decodeInstanceFromVis(vf, vis_id);
                GpuDrawInstance inst = ((GpuDrawInstance*)vf.instances_bda)[inst_idx];
                GpuMaterial mat = ((GpuMaterial*)vf.materials_bda)[inst.material_idx];
                bin = min(uint(round(mat.pbr_params.w)), MATERIAL_BIN_COUNT - 1u);
            }
            uint dummy;
            InterlockedOr(s_bin_mask, 1u << bin, dummy);
        }
    }

    GroupMemoryBarrierWithGroupSync();

    if (gtid.x == 0u && gtid.y == 0u && s_bin_mask != 0u) {
        uint* mat_args = (uint*)vf.mat_args_bda;
        uint* tile_lists = (uint*)vf.mat_tile_lists_bda;
        uint packed_tile = (groupID.y << 16u) | (groupID.x & 0xFFFFu);
        uint emitted = 0u;
        [unroll]
        for (uint b = 0u; b < MATERIAL_BIN_COUNT; ++b) {
            if ((s_bin_mask & (1u << b)) != 0u) {
                uint slot = 0u;
                InterlockedAdd(mat_args[b * 4u + 3u], 1u, slot);
                if (slot < pc.max_tiles_per_bin) {
                    tile_lists[b * pc.max_tiles_per_bin + slot] = packed_tile;
                    uint dummy;
                    InterlockedMax(mat_args[b * 4u + 0u], slot + 1u, dummy);
                    mat_args[b * 4u + 1u] = 1u;
                    mat_args[b * 4u + 2u] = 1u;
                    emitted += 1u;
                }
            }
        }
        if (emitted > 0u && vf.cluster_args_bda != 0) {
            uint dummy;
            InterlockedAdd(((uint*)vf.cluster_args_bda)[60], emitted, dummy);
        }
    }
}
