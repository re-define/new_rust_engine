import common;

[[vk::push_constant]] ConstantBuffer<VsmRaster> raster;

[shader("fragment")]
void fs_main(float4 pos : SV_Position, [[vk::location(0)]] nointerpolation uint view : LOC0) {
    writeVsmDepth(raster, view, uint2(pos.xy), pos.z);
}
