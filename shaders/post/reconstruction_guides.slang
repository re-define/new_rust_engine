#pragma once
// Shared conversions used by the provider input pass and GPU contract tests.
float2 previousOffset(GpuCamera cam,float2 ndc,float4 world,float4 motion) {
    if((cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0)return 0;
    // Mesh, skinned meshlet and voxel velocities are unjittered current -
    // previous UV. A provider consumes the opposite sign in input pixels.
    if(motion.z>0 && all(isfinite(motion.xy)))return -motion.xy;
    // Valid geometry (`motion.w > 0`) with invalidated/off-screen history (`motion.z <= 0`)
    // must NOT fall back to static camera reprojection (which ghosts `(0,0)` on a static camera).
    if(motion.w>0)return float2(-2.0,-2.0);
    // A missing attribute (`motion == 0`, e.g. sky) falls back to static reprojection.
    // A homogeneous direction (w=0) removes camera translation for a sky sample.
    float4 last=mul(cam.prev_view_proj,world);
    if(last.w<=1e-6 || any(!isfinite(last)))return 0;
    return clamp((last.xy/last.w-ndc-cam.jitter_and_flags.xy)*0.5,-1.0,1.0);
}

float reflectedDistance(uint metadata) {
    // Raw SpecularSignal stores 1/64 m. Misses carry the far sentinel.
    uint units=metadata&65535;
    return units!=0 ? float(units)*(1.0/64.0) : 65504.0;
}
