// Only included by ray-query entry points. Convert the persistent TLAS BDA
// directly so that the portable pipeline layout needs no AS descriptor.
RaytracingAccelerationStructure rayScene(uint64_t addr) {
    RaytracingAccelerationStructure scene = spirv_asm {
        result:$$RaytracingAccelerationStructure = OpConvertUToAccelerationStructureKHR $addr;
    };
    return scene;
}

bool occluded(uint64_t addr, float3 origin, float3 dir, float distance) {
    RayDesc ray = {origin, 0.003, dir, max(0.003, distance)};
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE> query;
    query.TraceRayInline(rayScene(addr), 0, 255, ray);
    while (query.Proceed()) {}
    return query.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
}
