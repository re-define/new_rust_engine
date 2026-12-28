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
void testCoverage(Caster v) {
    GpuCamera cam=*(GpuCamera*)pc.camera;
    GpuMaterial m=((GpuMaterial*)cam.cull_materials_bda)[v.material];
    if (m.pbr_params.z>0) {
        GpuVisFrameDesc f=*(GpuVisFrameDesc*)cam.vis_frame_bda;
        if(coverage(cam,f.vt_table_bda,m,v.uv,ddx(v.uv),ddy(v.uv))<m.pbr_params.z) discard;
    }
}
[shader("fragment")]
void fs_main(Caster v) {
    testCoverage(v);
    writeVsmDepth(pc.raster, v.view, uint2(v.pos.xy), v.pos.z);
}
[shader("fragment")]
void fs_far(Caster v) {
    testCoverage(v);
}
