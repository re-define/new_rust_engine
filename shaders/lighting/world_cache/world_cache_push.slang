struct WorldUpdate {
    uint64_t camera, cache, vertices, sums, vis, tlas, bindings, feedback;
    uint64_t exitance, exposure;
    uint gbuf, motion, paths, noise;
    uint sky, brdf, reflections, pad;
};
[[vk::push_constant]] ConstantBuffer<WorldUpdate> pc;

// The stamp is followed by two uint4s. The free-list end is frozen
// before trace so that an old hole can never alias a fresh allocation.
static const uint WORLD_HEAD=0, WORLD_HOLES=1, WORLD_LIVE=2, WORLD_FREE_END=3;
static const uint WORLD_PREVIOUS=4, WORLD_RESET=5, WORLD_TTL=6, WORLD_EXPOSURE=7;
uint* allocator() {
    static_assert(WC_HEADER_BYTES==48, "world stamp and allocator");
    return (uint*)(pc.cache+16);
}
uint vertexCount() { return pc.paths*WC_BOUNCES; }
WorldSum* observations() {
    static_assert(sizeof(WorldSum)==STRIDE_WC_SUM, "WorldSum stride differs from host allocation");
    return (WorldSum*)(pc.sums+16);
}
// At most one non-terminal vertex per path can publish an observation.
// Layout after the indirect header: sums[paths], claims[capacity], rows[paths].
uint* rowClaims() {
    static_assert(WC_BOUNCES==2u, "one WorldCache observation per two-vertex path");
    return (uint*)(observations()+pc.paths);
}
uint* claimedRows() { return rowClaims()+WC_CAPACITY; }
