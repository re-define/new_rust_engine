#ifndef WORLD_LIGHT_GRID_DEFINED
#define WORLD_LIGHT_GRID_DEFINED
#include "sampling/distribution.slang"
// Secondary rays may land behind the camera. Quantize to the same world
// cells as the camera moves. Coordinates are small and camera relative.
static const int3 WORLD_GRID = int3(WORLD_LIGHT_XZ,WORLD_LIGHT_Y,WORLD_LIGHT_XZ);
float3 gridOrigin(GpuCamera cam) {
    return -float3(WORLD_GRID/2)*float(WORLD_LIGHT_CELL)-cam.cacheFraction;
}
uint worldCellIndex(int3 c) {
    return uint(c.x+WORLD_GRID.x*(c.y+WORLD_GRID.y*c.z))*WORLD_LIGHT_STRIDE;
}
// Lamp revisions and two difference grids follow the packed lists.
// The final scan folds static edits into the lamp stamp. The separate
// dynamic stamp lets fully remeasured receivers keep temporal support.
uint influenceIndex(int3 c) {
    return WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y*WORLD_LIGHT_STRIDE
        + uint(c.x+WORLD_GRID.x*(c.y+WORLD_GRID.y*c.z));
}

uint geometryIndex(int3 c) {
    return WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y+influenceIndex(c);
}

uint dynamicIndex(int3 c) {
    return WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y+geometryIndex(c);
}

// The leading lamps always have unit weight. Every remaining emitter
// has the same inclusion probability in a fixed-size sample without replacement.
float tailWeight(uint population) {
    return max(1.0,float(population)/float(WORLD_LIGHT_TAIL));
}
struct LocalRevisions {
    uint structural;
    uint moving;
};
LocalRevisions revisionsAt(GpuCamera cam,float3 p,bool geometryOnly=false) {
    int3 c=int3(floor((p-gridOrigin(cam))/float(WORLD_LIGHT_CELL)));
    if(any(c<0)||any(c>=WORLD_GRID))return (LocalRevisions)0;
    uint* grid=(uint*)cam.world_light_grid;
    LocalRevisions stamps={grid[geometryOnly?geometryIndex(c):influenceIndex(c)],grid[dynamicIndex(c)]};
    return stamps;
}
// A color or power edit does not move a blocker. Visibility proposals can
// survive it; measured direct/indirect lighting still uses the full stamp.
uint occluderRevision(GpuCamera cam,float3 p) {
    LocalRevisions stamps=revisionsAt(cam,p,true);
    return stamps.structural+stamps.moving;
}
// Reusing a world-space lighting or visibility sample without remeasuring
// the path requires the stricter stamp, including moving occluders.
uint localRevision(GpuCamera cam,float3 p) {
    LocalRevisions stamps=revisionsAt(cam,p);
    return stamps.structural+stamps.moving;
}
uint illuminationKey(GpuCamera cam,uint revision) {
    return cam.skyRevision ^ revision
        ^ (cam.camera_flags&(CAMERA_FLAG_SUN_SHADOW|CAMERA_FLAG_LOCAL_SHADOW));
}
uint incidentKey(GpuCamera cam,float3 p) {
    return illuminationKey(cam,localRevision(cam,p));
}
// Static world/radiance cache invalidation ignores transient moving actors
// in the 4m cell (matching UE 5.10 Lumen), letting temporal EMA adapt smoothly.
uint structuralIncidentKey(GpuCamera cam,float3 p) {
    return illuminationKey(cam,revisionsAt(cam,p).structural);
}

float3 limitRadiance(float3 rgb) {
    rgb=max(0.0,rgb);
    return rgb * (32.0/max(32.0,max(rgb.x,max(rgb.y,rgb.z))));
}
// Preserve the receiver signature separately. An indirect light source can
// change even when depth, normal and motion are all unchanged.
uint historyLighting(GpuCamera cam,float3 p) {
    // Every screen path is retested. Reject changes at the measured
    // hit, not all directions in the four-metre neighborhood of a mover.
    return mixBits(illuminationKey(cam,revisionsAt(cam,p).structural)^cam.surfaceEpoch)>>18;
}
uint4 worldStamp(GpuCamera cam,bool hardware) {
    uint mode=(hardware?1u:0u)|(cam.camera_flags&(CAMERA_FLAG_LOCAL_SHADOW|CAMERA_FLAG_SUN_SHADOW|CAMERA_FLAG_HARDWARE_TRACE|CAMERA_FLAG_STATIC_RAYS));
    return uint4(cam.screen_and_counts.w,cam.surfaceEpoch,cam.skyRevision,mode^0x57434c31u);
}
#endif
