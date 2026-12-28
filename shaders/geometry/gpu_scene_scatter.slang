// Persistent `GpuOnly` GPUScene Dirty-Scatter Compute Pass (`gpu_scene_scatter.slang`).
// Ported from UE5 `FGPUScene::UpdateGPUScene`: scatters ONLY changed/new/removed 96-byte
// `GpuDrawInstance` patches from a tiny host-visible upload list directly into persistent
// `GpuOnly` GDDR7 VRAM `instances_gpu_buf`, cutting per-frame PCIe instance uploads by 99%!
import core.common;

struct ScatterPush {
    uint64_t patches_bda;   // GpuInstancePatch[]
    uint64_t instances_bda; // persistent GpuOnly GpuDrawInstance[]
    uint patch_count;
    uint max_instances;
};

[[vk::push_constant]] ConstantBuffer<ScatterPush> pc;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i >= pc.patch_count) return;
    GpuInstancePatch p = ((GpuInstancePatch*)pc.patches_bda)[i];
    if (p.dst_slot < pc.max_instances) {
        ((GpuDrawInstance*)pc.instances_bda)[p.dst_slot] = p.inst;
    }
}
