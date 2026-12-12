#include "../../../shaders/ray_query.slang"
struct TestPush {uint64_t tlas; uint64_t result;};
[[vk::push_constant]] ConstantBuffer<TestPush> pc;
[shader("compute")]
[numthreads(3,1,1)]
void main(uint3 tid:SV_DispatchThreadID) {
    float x = 0.25 + 0.5 * tid.x;
    ((uint*)pc.result)[tid.x] = occluded(pc.tlas, float3(x,x,1), float3(0,0,-1), 2.0) ? 1u : 0u;
}
