#include "../../../shaders/raytracing/ray_query.slang"
struct TestPush {uint64_t tlas; uint64_t result;};
[[vk::push_constant]] ConstantBuffer<TestPush> pc;
[shader("compute")]
[numthreads(4,1,1)]
void main(uint3 tid:SV_DispatchThreadID) {
    float x = 0.25 + 0.5 * tid.x;
    float3 p = tid.x == 3 ? float3(2.25,0.25,1) : float3(x,x,1);
    RayDesc ray = {p,0.003,float3(0,0,-1),2.0};
    RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
    q.TraceRayInline(rayScene(pc.tlas),0,RAY_SURFACE,ray);
    while (q.Proceed()) {}
    uint4 data = 0;
    if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT) {
        uint2 uv = uint2(round(q.CommittedTriangleBarycentrics()*256));
        data = uint4(q.CommittedInstanceID(),q.CommittedClusterID(),q.CommittedPrimitiveIndex(),uv.x | (uv.y<<8));
    }
    // Surface-only instances must never occlude a light.
    if (occluded(pc.tlas,p,ray.Direction,2.0)) data.x = 0xffffffff;
    ((uint4*)pc.result)[tid.x] = data;
}
