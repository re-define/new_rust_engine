#ifndef LIGHTING_CACHE_COMMON
#define LIGHTING_CACHE_COMMON
void sumCache(uint64_t feedback,uint slot,uint value) {
    uint count=WaveActiveSum(value);
    if(WaveIsFirstLane() && count>0) InterlockedAdd(((uint*)feedback)[slot],count);
}
void countCache(uint64_t feedback,uint slot) {
    sumCache(feedback,slot,1u);
}
uint64_t viewFeedback(GpuCamera cam) {
    return (*(GpuVisFrameDesc*)cam.vis_frame_bda).feedback_bda;
}
uint cacheFace(float3 n) {
    float3 a=abs(n);
    uint axis=a.x>=a.y?(a.x>=a.z?0u:2u):(a.y>=a.z?1u:2u);
    return 2*axis + (n[axis]<0?1u:0u);
}
#endif
