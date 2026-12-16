#ifndef WORLD_LIGHT_GRID_DEFINED
#define WORLD_LIGHT_GRID_DEFINED
// Secondary rays may land behind the camera. Quantize to the same world
// cells as the camera moves. Coordinates are small and camera relative.
static const int3 WORLD_GRID = int3(WORLD_LIGHT_XZ,WORLD_LIGHT_Y,WORLD_LIGHT_XZ);
float3 gridOrigin(GpuCamera cam) {
    return -float3(WORLD_GRID/2)*float(WORLD_LIGHT_CELL)-cam.cacheFraction;
}
uint worldCellIndex(int3 c) {
    return uint(c.x+WORLD_GRID.x*(c.y+WORLD_GRID.y*c.z))*WORLD_LIGHT_SLOTS;
}
// One extra uint per cell stores a conservative light revision for
// history, including nearby lights whose influence is indirect only.
uint influenceIndex(int3 c) {
    return WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y*WORLD_LIGHT_SLOTS
        + uint(c.x+WORLD_GRID.x*(c.y+WORLD_GRID.y*c.z));
}

uint localRevision(GpuCamera cam,float3 p) {
    int3 c=int3(floor((p-gridOrigin(cam))/float(WORLD_LIGHT_CELL)));
    if(any(c<0)||any(c>=WORLD_GRID))return 0;
    return ((uint*)cam.world_light_grid)[influenceIndex(c)];
}
uint incidentKey(GpuCamera cam,float3 p) {
    return cam.skyRevision ^ localRevision(cam,p)
        ^ (cam.camera_flags&(CAMERA_FLAG_SUN_SHADOW|CAMERA_FLAG_LOCAL_SHADOW));
}
#endif
