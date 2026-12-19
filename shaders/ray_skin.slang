import common;

struct SkinPush {
    uint64_t input, actors, matrices, output;
    uint count;
    uint vertex_count;
    uint pose_stride;
    uint _pad;
};
[[vk::push_constant]] ConstantBuffer<SkinPush> pc;

[shader("compute")]
[numthreads(128,1,1)]
void cs_main(uint3 id:SV_DispatchThreadID) {
    uint index = id.y * (65535u*128u) + id.x;
    if (index >= pc.count) return;
    uint local_v = index;
    uint actor_idx;
    uint64_t dst_base = pc.output;
    uint stride_count = pc.count;
    if (pc.vertex_count > 0) {
        actor_idx = index / pc.vertex_count;
        local_v = index - actor_idx * pc.vertex_count;
        dst_base = pc.output + uint64_t(actor_idx) * uint64_t(pc.pose_stride);
        stride_count = pc.vertex_count;
    }
    uint64_t vertex = pc.input + uint64_t(local_v)*28;
    float3 bind = *(float3*)vertex;
    if (pc.vertex_count == 0) {
        actor_idx = *(uint*)(vertex+20);
    }
    uint4 range = ((uint4*)pc.actors)[actor_idx];
    uint4 joints;
    float4 weights;
    unpackSkinVertex(vertex+12,0,joints,weights);
    float3 p = 0, n = 0, delta = 0;
    float3 normal = unpackVertexNormal(*(uint*)(vertex+24));
    [unroll] for (uint i=0; i<4; ++i) {
        uint joint=min(joints[i],range.y-1);
        float4x4 bone = ((float4x4*)pc.matrices)[range.x+joint];
        float3 current=mul(bone,float4(bind,1)).xyz;
        n += weights[i] * mul((float3x3)bone,normal);
        p += weights[i] * current;
        if(range.w!=range.x && weights[i]>0) {
            float4x4 previous=((float4x4*)pc.matrices)[range.w+joint];
            delta+=weights[i]*(mul(previous,float4(bind,1)).xyz-current);
        }
    }
    // Fade to bind pose only at the outside of the wind tracing radius.
    float strength=asfloat(range.z);
    if(strength<1.0) {
        p=lerp(bind,p,strength);
        n=lerp(normal,n,strength);
    }
    ((float3*)dst_base)[local_v] = p;
    ((float3*)(dst_base+uint64_t(stride_count)*16))[local_v]=strength*delta;
    int2 oct = int2(round(octEncode(dot(n,n)>1e-12 ? normalize(n) : normal)*32767));
    ((uint*)(dst_base+uint64_t(stride_count)*12))[local_v]=(uint(oct.x)&65535u) | (uint(oct.y)<<16);
}
