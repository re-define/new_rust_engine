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
    GpuCamera cam=*(GpuCamera*)pc.camera;
    GpuMaterial m=((GpuMaterial*)cam.cull_materials_bda)[v.material];
    if (m.pbr_params.z>0) {
        GpuVisFrameDesc f=*(GpuVisFrameDesc*)cam.vis_frame_bda;
        if(coverage(cam,f.vt_table_bda,m,v.uv,duv_dx,duv_dy)<m.pbr_params.z) discard;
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
    testCoverage(v, duv_dx, duv_dy);
    writeVsmDepthAt(pc.raster, index, v.pos.z);
}
[shader("fragment")]
void fs_far(Caster v) {
    testCoverage(v, ddx(v.uv), ddy(v.uv));
}
