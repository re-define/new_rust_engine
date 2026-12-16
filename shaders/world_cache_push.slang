struct WorldUpdate {
    uint64_t camera, cache, vertices, sums, vis, tlas, bindings, feedback;
    uint64_t exitance;
    uint gbuf, motion;
    uint paths, phases;
};
[[vk::push_constant]] ConstantBuffer<WorldUpdate> pc;

// Header after the stamp. x is the free count, y the number of new
// reservations, z the reset bit, w the allowed unused age for this frame.
uint* allocator() { return (uint*)(pc.cache+16); }
