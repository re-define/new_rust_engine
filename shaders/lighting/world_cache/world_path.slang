#ifndef WORLD_PATH_INCLUDED
#define WORLD_PATH_INCLUDED

// Absolute dimensions keep the path independent of skipped branches or
// the order in which wavefronts resolve its material and direct lighting.
static const uint WORLD_SEED_LOBE=0;
static const uint WORLD_SELECT_LIGHT=1;
static const uint WORLD_AREA_SAMPLE=2;
// Slot 3 is reserved so WORLD_DIRECTION stays at 4 within the 5-dimension stride.
static const uint WORLD_DIRECTION=4;

uint3 worldDimension(uint2 path,uint frame,uint vertex,uint dimension) {
    return uint3(path,5u*(frame*WC_BOUNCES+vertex)+dimension);
}
uint2 worldVertexCoord(uint2 size,uint vertex) {
    uint2 paths=(size+WC_TILE-1u)/WC_TILE;
    uint index=vertex/WC_BOUNCES;
    return uint2(index%paths.x,index/paths.x+paths.y*(vertex%WC_BOUNCES));
}
#endif
