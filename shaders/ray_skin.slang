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
    uint64_t vertex = pc.input + uint64_t(index)*28;
    float3 bind = *(float3*)vertex;
    uint4 range = ((uint4*)pc.actors)[*(uint*)(vertex+20)];
    uint4 joints;
    float4 weights;
    unpackSkinVertex(vertex+12,0,joints,weights);
    float3 p = 0, n = 0;
    float3 normal = unpackVertexNormal(*(uint*)(vertex+24));
    [unroll] for (uint i=0; i<4; ++i) {
        float4x4 bone = ((float4x4*)pc.matrices)[range.x+min(joints[i],range.y-1)];
        n += weights[i] * mul((float3x3)bone,normal);
        p += weights[i] * mul(bone,float4(bind,1)).xyz;
    }
    // Fade to bind pose only at the outside of the wind tracing radius.
    float strength=asfloat(range.z);
    if(strength<1.0) {
        p=lerp(bind,p,strength);
        n=lerp(normal,n,strength);
    }
    ((float3*)pc.output)[index] = p;
    int2 oct = int2(round(octEncode(dot(n,n)>1e-12 ? normalize(n) : normal)*32767));
    ((uint*)(pc.output+pc.count*12))[index]=(uint(oct.x)&65535u) | (uint(oct.y)<<16);
}
