// Only included by ray-query entry points. Convert the persistent TLAS BDA
// directly so that the portable pipeline layout needs no AS descriptor.
RaytracingAccelerationStructure rayScene(uint64_t addr) {
    RaytracingAccelerationStructure scene = spirv_asm {
        result:$$RaytracingAccelerationStructure = OpConvertUToAccelerationStructureKHR $addr;
    };
    return scene;
}

static const uint RAY_SHADOW = 1u;
static const uint RAY_SURFACE = 2u;

bool occluded(uint64_t addr, float3 origin, float3 dir, float distance, float tMin=0.003) {
    RayDesc ray = {origin, tMin, dir, max(tMin, distance)};
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> query;
    query.TraceRayInline(rayScene(addr), 0, RAY_SHADOW, ray);
    while (query.Proceed()) {}
    return query.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
}
