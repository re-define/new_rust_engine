// Static caster membership is recomputed per absolute light page. This catches
// both sides of a move or removal, even when the old page was offscreen.
import core.common;
import geometry.ndag;

struct VsmInvalidPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_dynamic_mask_bda; // 10 dynamic words followed by 320 uint2 signatures
    uint64_t skin_mats_bda;
    uint dyn_count;
    uint static_low;
};

[[vk::push_constant]] ConstantBuffer<VsmInvalidPush> pc;

uint meshRevision(GpuCamera cam, uint meshIndex) {
    GpuMeshTableEntry mesh = ((GpuMeshTableEntry*)cam.mesh_table_bda)[meshIndex];
    if (mesh.cluster_asset_bda == 0) return mixBits(meshIndex);
    uint aid = (*(GpuClusterAsset*)mesh.cluster_asset_bda).runtime_asset_id;
    uint revision = ((uint*)(pc.vsm_frame_bda + uint64_t(sizeof(GpuVsmFrame))))[aid];
    return mixBits(meshIndex ^ mixBits(revision));
}

// Shading-only edits to opaque materials do not invalidate depths. Slot
// recycling cannot resurrect an old cutout's contribution to a static page.
uint casterMaterial(GpuCamera cam, uint slot) {
    GpuMaterial m = ((GpuMaterial*)cam.cull_materials_bda)[slot];
    return m.pbr_params.z > 0 ? mixBits(m.revision) : 0;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint total = pc.dyn_count + (GPU_MAX_INSTANCES - pc.static_low);
    if (tid.x >= total) return;
    uint i = (tid.x < pc.dyn_count) ? tid.x : (pc.static_low + (tid.x - pc.dyn_count));

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[i];
    if (inst.bounds_sphere.w < 0.0) return;

    if ((instFlags(inst) & INST_FLAG_CAST_SHADOW_NEAR) == 0u) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
    uint* mask = (uint*)pc.vsm_dynamic_mask_bda;
    float3 center = instBoundsCenterRel(inst, cam);
    float2 xy = mul(f.world_to_sun, float4(center+cam.camera_world_pos.xyz, 1.0)).xy;
    bool dynamic = vsmDynamic(inst);
    // The invalidation footprint must cover every page the traversal can draw.
    // Preserve stable membership for cached wind, include each attachment's
    // actual skin transforms and displacement for a moving caster.
    float r = max(inst.bounds_sphere.w,0.5)+0.75;
    uint asm_cnt = instAssemblyCount(inst);
    uint asm_off = instAssemblyOffset(inst);
    if (asm_cnt==0u)
        r += materialEnvelope(cam,instMaterialIdx(inst),extentScale(instModelRel(inst,cam)));
    if (dynamic || asm_cnt>0u) {
        for (uint p=0u; p<max(1u,asm_cnt); ++p) {
            uint slot = asm_cnt==0u ? ASSEMBLY_PART_NONE : asm_off+p;
            DagPart d;
            if (!openPart(cam,inst,pc.skin_mats_bda,slot,false,d)) continue;
            float4 b = nodeBounds(d,inst,pc.skin_mats_bda,dagNode(d,0u));
            r = max(r,distance(center,b.xyz)+b.w);
        }
    }
    uint key = 0u;
    if (!dynamic) {
        // Physical slots and assembly offsets can move when an unrelated
        // cell retires. The key follows the entity generation and geometry.
        key = mixBits(inst.motion_key);
        if (asm_cnt == 0u) {
            key ^= meshRevision(cam, instMeshIdx(inst)) ^ casterMaterial(cam,instMaterialIdx(inst));
        } else {
            for (uint p = 0u; p < asm_cnt; ++p) {
                GpuAssemblyPart part = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[asm_off + p];
                key = mixBits(key ^ meshRevision(cam, part.part_mesh_idx) ^ casterMaterial(cam,part.part_material_idx));
            }
        }
        uint4 a = asuint(inst.model_row0);
        uint4 b = asuint(inst.model_row1);
        uint4 c = asuint(inst.model_row2);
        [unroll] for (uint j = 0u; j < 4u; ++j) {
            key = mixBits(key ^ a[j]);
            key = mixBits(key ^ b[j]);
            key = mixBits(key ^ c[j]);
        }
    }
    for (uint l = 0u; l < VSM_LEVELS; ++l) {
        uint64_t coverage = vsmCoverage(f, l, xy, r.xx);
        for (uint part = 0u; part < 2u; ++part) {
            uint bits = uint(coverage >> (32u * part));
            uint word = 2u * l + part;
            // Wave-coalesce dynamic page-mask bit-ORs into 1 global atomic per word!
            uint dynBits = WaveActiveBitOr(dynamic ? bits : 0u);
            if (WaveIsFirstLane() && dynBits != 0u) {
                InterlockedOr(mask[word], dynBits);
            }
            if (!dynamic && bits != 0u) {
                while (bits != 0u) {
                    uint vid = word * 32u + firstbitlow(bits);
                    InterlockedAdd(mask[VSM_MASK_WORDS + vid * 2u], key);
                    InterlockedXor(mask[VSM_MASK_WORDS + vid * 2u + 1u], mixBits(key));
                    bits &= bits - 1u;
                }
            }
        }
    }
}
