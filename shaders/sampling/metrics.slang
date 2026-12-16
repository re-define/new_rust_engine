#ifndef SAMPLING_METRICS_INCLUDED
#define SAMPLING_METRICS_INCLUDED
void accumulateCounter(uint64_t feedback,uint slot,uint value) {
    uint count=WaveActiveSum(value);
    if(WaveIsFirstLane() && count>0) InterlockedAdd(((uint*)feedback)[slot],count);
}
void incrementCounter(uint64_t feedback,uint slot) {
    accumulateCounter(feedback,slot,1u);
}
uint64_t viewFeedback(GpuCamera cam) {
    return (*(GpuVisFrameDesc*)cam.vis_frame_bda).feedback_bda;
}
// fresh candidates, admitted temporal/spatial reservoirs, reused winners.
void recordResampling(GpuCamera cam,uint base,uint4 stats) {
    uint64_t feedback=viewFeedback(cam);
    [unroll]for(uint i=0;i<4;i++)accumulateCounter(feedback,base+i,stats[i]);
}
#endif
