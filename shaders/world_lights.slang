// Secondary rays may land behind the camera. Quantize to the same world
// cells as the camera moves. Coordinates are small and camera relative.
static const int3 WORLD_GRID = int3(WORLD_LIGHT_XZ,WORLD_LIGHT_Y,WORLD_LIGHT_XZ);
float3 gridOrigin(GpuCamera cam) {
    return -(float3(WORLD_GRID/2)+frac(cam.camera_world_pos.xyz/float(WORLD_LIGHT_CELL)))*float(WORLD_LIGHT_CELL);
}
uint worldCellIndex(int3 c) {
    return uint(c.x+WORLD_GRID.x*(c.y+WORLD_GRID.y*c.z))*WORLD_LIGHT_SLOTS;
}
