#ifndef WORLD_LIGHT_GRID_DEFINED
#define WORLD_LIGHT_GRID_DEFINED
// Secondary rays may land behind the camera. Quantize to the same world
// cells as the camera moves. Coordinates are small and camera relative.
static const int3 WORLD_GRID = int3(WORLD_LIGHT_XZ,WORLD_LIGHT_Y,WORLD_LIGHT_XZ);
float3 gridOrigin(GpuCamera cam) {
    return -float3(WORLD_GRID/2)*float(WORLD_LIGHT_CELL)-cam.cacheFraction;
}
uint worldCellIndex(int3 c) {
    return uint(c.x+WORLD_GRID.x*(c.y+WORLD_GRID.y*c.z))*WORLD_LIGHT_STRIDE;
}
// The revision after the light lists also covers nearby geometry that
// may block a bounce without changing the visible receiver or emitter.
uint influenceIndex(int3 c) {
    return WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y*WORLD_LIGHT_STRIDE
        + uint(c.x+WORLD_GRID.x*(c.y+WORLD_GRID.y*c.z));
}

uint geometryIndex(int3 c) {
    return WORLD_LIGHT_XZ*WORLD_LIGHT_XZ*WORLD_LIGHT_Y+influenceIndex(c);
}

// The leading lamps always have unit weight. Every remaining emitter
// has the same inclusion probability in a fixed-size sample without replacement.
float tailWeight(uint population) {
    return max(1.0,float(population)/float(WORLD_LIGHT_TAIL));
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

float3 limitRadiance(float3 rgb) {
    rgb=max(0.0,rgb);
    return rgb * (32.0/max(32.0,max(rgb.x,max(rgb.y,rgb.z))));
}
float lightLuma(float3 v) { return dot(v,float3(0.2126,0.7152,0.0722)); }
uint4 worldStamp(GpuCamera cam,bool hardware) {
    uint mode=(hardware?1u:0u)|(cam.camera_flags&(CAMERA_FLAG_LOCAL_SHADOW|CAMERA_FLAG_SUN_SHADOW));
    return uint4(cam.screen_and_counts.w,cam.surfaceEpoch,cam.skyRevision,mode^0x57434c31u);
}
#endif
