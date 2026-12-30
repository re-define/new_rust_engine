import core.common;
import core.virtual_texture;

// Shared prefix of the indexed and cluster caster pushes.
struct CasterPush {
    VsmRaster raster;
    uint64_t camera;
};
[[vk::push_constant]] ConstantBuffer<CasterPush> pc;

struct Caster {
    float4 pos:SV_Position;
    [[vk::location(0)]] nointerpolation uint view : LOC0;
    [[vk::location(1)]] nointerpolation uint material : LOC1;
    [[vk::location(2)]] float2 uv : LOC2;
};
void testCoverage(Caster v, float2 duv_dx, float2 duv_dy) {
    GpuCamera* cam_ptr = (GpuCamera*)pc.camera;
    GpuMaterial* m_ptr = &((GpuMaterial*)cam_ptr->cull_materials_bda)[v.material];
    float cutoff = m_ptr->pbr_params.z;
    if (cutoff > 0.0) {
        uint64_t vt_table_bda = ((GpuVisFrameDesc*)cam_ptr->vis_frame_bda)->vt_table_bda;
        if (coverage(*cam_ptr, vt_table_bda, *m_ptr, v.uv, duv_dx, duv_dy) < cutoff) discard;
    }
}
[shader("fragment")]
void fs_main(Caster v) {
    // Evaluate quad UV derivatives before any early return (SPIR-V uniform quad rule).
    float2 duv_dx = ddx(v.uv);
    float2 duv_dy = ddy(v.uv);
    uint index;
    // Skip material/VT alpha fetch completely on clean or unallocated VSM pages!
    if (!vsmResolveDirtyTexel(pc.raster, v.view, uint2(v.pos.xy), index)) return;
    // Attachmentless Early-Z pre-check BEFORE `testCoverage`: sole side effect is monotonic
    // `InterlockedMax(*dst, key)`, so returning when `*dst >= key` is bit-identical.
    uint key = vsmDepthKey(pc.raster, v.pos.z);
    uint* dst = &((uint*)pc.raster.depth)[index];
    if (*dst >= key) return;
    testCoverage(v, duv_dx, duv_dy);
    if (*dst < key) InterlockedMax(*dst, key);
}
[shader("fragment")]
void fs_far(Caster v) {
    testCoverage(v, ddx(v.uv), ddy(v.uv));
}
