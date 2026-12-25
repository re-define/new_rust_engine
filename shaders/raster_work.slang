#ifndef RASTER_WORK_INCLUDED
#define RASTER_WORK_INCLUDED

// Used only by dedicated audit entries. Normal variants use the no-result
// atomic and do not issue subgroup ballots or touch the feedback buffer.
void auditSum(uint64_t feedback, uint word, uint value) {
    uint total=WaveActiveSum(value);
    if (WaveIsFirstLane() && total!=0)
        InterlockedAdd(((uint*)feedback)[word],total);
}

// Lost means that a closer depth or a winning equal-depth tie already
// existed at the atomic. A winner may still be overwritten later.
bool submitVisibility<let AUDIT : bool>(uint64_t* vis, uint i, uint64_t key) {
    if (AUDIT) {
        uint64_t old;
        InterlockedMax(vis[i],key,old);
        return old>=key;
    }
    InterlockedMax(vis[i],key);
    return false;
}

#endif
