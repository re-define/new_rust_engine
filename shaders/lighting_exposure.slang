#ifndef LIGHTING_EXPOSURE_INCLUDED
#define LIGHTING_EXPOSURE_INCLUDED
// Use only a contiguous, completed exposure estimate. HDR history
// stays in scene-linear units across changes of camera exposure.
float lightingExposure(GpuCamera cam,uint64_t bufferAddress,bool reset) {
    float ev=cam.camera_response.x;
    if(!reset && bufferAddress!=0) {
        uint* exposure=(uint*)bufferAddress;
        float adapted=asfloat(exposure[64]);
        if(exposure[67]!=0 && exposure[67]==cam.screen_and_counts.w && isfinite(adapted))
            ev=adapted;
    }
    return exp2(clamp(ev,-12.0,12.0));
}
#endif
