// Static caster membership is recomputed per absolute light page. This catches
// both sides of a move or removal, even when the old page was offscreen.
import common;

struct VsmInvalidPush {
    uint64_t camera_bda;
    uint64_t instances_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_dynamic_mask_bda; // 10 dynamic words followed by 320 uint2 signatures
    uint instance_count;
    uint _pad0;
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

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i >= pc.instance_count) return;

    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[i];

    if ((instFlags(inst) & INST_FLAG_CAST_SHADOW_NEAR) == 0u) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
    uint* mask = (uint*)pc.vsm_dynamic_mask_bda;
    float3 center = instBoundsCenterRel(inst, cam) + cam.camera_world_pos.xyz;
    float2 xy = mul(f.world_to_sun, float4(center, 1.0)).xy;
    float r = max(inst.bounds_sphere.w, 0.5) + 0.75;
    bool dynamic = vsmDynamic(inst);
    uint key = 0u;
    if (!dynamic) {
        // Physical slots and assembly offsets can move when an unrelated
        // cell retires. The key follows the entity generation and geometry.
        key = mixCaster(inst.motion_key);
        if (inst.assembly_transform_count == 0u) {
            key ^= meshRevision(cam, inst.mesh_idx);
        } else {
            for (uint p = 0u; p < inst.assembly_transform_count; ++p) {
                GpuAssemblyPart part = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[inst.assembly_transform_offset + p];
                key = mixCaster(key ^ meshRevision(cam, part.part_mesh_idx));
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
        uint64_t coverage = vsmCoverage(f, l, xy, r);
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
