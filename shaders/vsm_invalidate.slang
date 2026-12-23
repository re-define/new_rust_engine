// Static caster membership is recomputed per absolute light page. This catches
// both sides of a move or removal, even when the old page was offscreen.
import common;
import ndag;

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

uint mixCaster(uint x) {
    x ^= x >> 16u;
    x *= 0x7feb352du;
    x ^= x >> 15u;
    x *= 0x846ca68bu;
    return x ^ (x >> 16u);
}

uint meshRevision(GpuCamera cam, uint meshIndex) {
    GpuMeshTableEntry mesh = ((GpuMeshTableEntry*)cam.mesh_table_bda)[meshIndex];
    if (mesh.cluster_asset_bda == 0) return mixCaster(meshIndex);
    uint aid = (*(GpuClusterAsset*)mesh.cluster_asset_bda).runtime_asset_id;
    uint revision = ((uint*)(pc.vsm_frame_bda + uint64_t(sizeof(GpuVsmFrame))))[aid];
    return mixCaster(meshIndex ^ mixCaster(revision));
}

// Shading-only edits to opaque materials do not invalidate depths. Slot
// recycling cannot resurrect an old cutout's contribution to a static page.
uint casterMaterial(GpuCamera cam, uint slot) {
    GpuMaterial m = ((GpuMaterial*)cam.cull_materials_bda)[slot];
    return m.pbr_params.z > 0 ? mixCaster(m.revision) : 0;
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
    if (inst.assembly_transform_count==0u)
        r += materialEnvelope(cam,inst.material_idx,extentScale(instModelRel(inst,cam)));
    if (dynamic || inst.assembly_transform_count>0u) {
        for (uint p=0u; p<max(1u,inst.assembly_transform_count); ++p) {
            uint slot = inst.assembly_transform_count==0u ? ASSEMBLY_PART_NONE : inst.assembly_transform_offset+p;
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
        key = mixCaster(inst.motion_key);
        if (inst.assembly_transform_count == 0u) {
            key ^= meshRevision(cam, inst.mesh_idx) ^ casterMaterial(cam,inst.material_idx);
        } else {
            for (uint p = 0u; p < inst.assembly_transform_count; ++p) {
                GpuAssemblyPart part = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[inst.assembly_transform_offset + p];
                key = mixCaster(key ^ meshRevision(cam, part.part_mesh_idx) ^ casterMaterial(cam,part.part_material_idx));
            }
        }
        uint4 a = asuint(inst.model_row0);
        uint4 b = asuint(inst.model_row1);
        uint4 c = asuint(inst.model_row2);
        [unroll] for (uint j = 0u; j < 4u; ++j) {
            key = mixCaster(key ^ a[j]);
            key = mixCaster(key ^ b[j]);
            key = mixCaster(key ^ c[j]);
        }
    }
    for (uint l = 0u; l < VSM_LEVELS; ++l) {
        uint64_t coverage = vsmCoverage(f, l, xy, r.xx);
        for (uint part = 0u; part < 2u; ++part) {
            uint bits = uint(coverage >> (32u * part));
            if (bits == 0u) continue;
            uint word = 2u * l + part;
            if (dynamic) {
                InterlockedOr(mask[word], bits);
            } else {
                while (bits != 0u) {
                    uint vid = word * 32u + firstbitlow(bits);
                    InterlockedAdd(mask[10u + vid * 2u], key);
                    InterlockedXor(mask[11u + vid * 2u], mixCaster(key));
                    bits &= bits - 1u;
                }
            }
        }
    }
}
