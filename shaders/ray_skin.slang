import common;

struct SkinPush {
    uint64_t input, actors, matrices, output;
    uint64_t count;
};
[[vk::push_constant]] ConstantBuffer<SkinPush> pc;

[shader("compute")]
[numthreads(128,1,1)]
void cs_main(uint3 id:SV_DispatchThreadID) {
    uint index = id.y * (65535u*128u) + id.x;
    if (index >= pc.count) return;
    uint64_t vertex = pc.input + uint64_t(index)*24;
    float3 bind = *(float3*)vertex;
    uint2 range = ((uint2*)pc.actors)[*(uint*)(vertex+20)];
    uint4 joints;
    float4 weights;
    unpackSkinVertex(vertex+12,0,joints,weights);
    float3 p = 0;
    [unroll] for (uint i=0; i<4; ++i) {
        float4x4 bone = ((float4x4*)pc.matrices)[range.x+min(joints[i],range.y-1)];
        p += weights[i] * mul(bone,float4(bind,1)).xyz;
    }
    ((float3*)pc.output)[index] = p;
}
