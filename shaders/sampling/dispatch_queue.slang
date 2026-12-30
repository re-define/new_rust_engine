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
    if(count==0u) return base;
    uint prevGroups=(base+63u)>>6u;
    uint groups=(base+count+63u)>>6u;
    if(groups>prevGroups && prevGroups<DISPATCH_ROW_GROUPS)
        InterlockedMax(queue[0],min(groups,DISPATCH_ROW_GROUPS));
    if(base==0u) {
        queue[2]=1u;
        uint rows=groups>DISPATCH_ROW_GROUPS
            ?(groups+DISPATCH_ROW_GROUPS-1u)/DISPATCH_ROW_GROUPS
            :1u;
        InterlockedMax(queue[1],rows);
    } else if(groups>DISPATCH_ROW_GROUPS) {
        uint prevRows=(prevGroups+DISPATCH_ROW_GROUPS-1u)/DISPATCH_ROW_GROUPS;
        uint rows=(groups+DISPATCH_ROW_GROUPS-1u)/DISPATCH_ROW_GROUPS;
        if(rows>prevRows) InterlockedMax(queue[1],rows);
    }
    return base;
}

// Call in the active subset. Each wave makes only one global reservation.
uint appendJob64(uint* queue) {
    uint prefix=WavePrefixCountBits(true);
    uint size=WaveActiveCountBits(true);
    uint base=0;
    if(WaveIsFirstLane())base=reserveJobs64(queue,size);
    return WaveReadLaneFirst(base)+prefix;
}
#endif
