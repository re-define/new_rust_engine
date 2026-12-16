#ifndef DISPATCH_QUEUE_INCLUDED
#define DISPATCH_QUEUE_INCLUDED
// A 16-byte header holds VkDispatchIndirectCommand followed by the
// exact number of live items. X fills first, then dispatch spills into Y.
uint linearGroup(uint3 group) {
    return group.x+group.y*DISPATCH_ROW_GROUPS;
}
uint linearThread64(uint3 id) {
    return id.x+id.y*(DISPATCH_ROW_GROUPS*64u);
}

// The producer guarantees capacity (one or fewer jobs per input) and
// starts with a zero count. Empty dispatches have zero X groups.
uint reserveJobs64(uint* queue,uint count) {
    uint base;
    InterlockedAdd(queue[3],count,base);
    uint groups=(base+count+63u)/64u;
    InterlockedMax(queue[0],min(groups,DISPATCH_ROW_GROUPS));
    if(base==0 && count>0) queue[2]=1;
    if(base==0 || groups>DISPATCH_ROW_GROUPS)
        InterlockedMax(queue[1],(groups+DISPATCH_ROW_GROUPS-1)/DISPATCH_ROW_GROUPS);
    return base;
}

// Call in the active subset. Each wave makes only one global reservation.
uint appendJob64(uint* queue) {
    uint prefix=WavePrefixSum(1u);
    uint size=WaveActiveSum(1u);
    uint base=0;
    if(WaveIsFirstLane())base=reserveJobs64(queue,size);
    return WaveReadLaneFirst(base)+prefix;
}
#endif
