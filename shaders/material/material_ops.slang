// Shader interpreter for the bounded SSA stream in engine-assets/material_graph.rs.
// Header = instruction count, packed outputs, texture mask, opacity stream offset.
// Every instruction is two uint4s. The second is an immediate for literals.
import core.common;
struct MaterialValues {
    float4 base, properties, emission;
    float4 albedo, orm, detail;
    float2 uv;
    float coverage;
};

void runMaterial(uint64_t address, float4 parameter, inout MaterialValues inputs) {
    uint4* program = (uint4*)address;
    uint4 header = program[0];
    float4 r[17];
    r[0] = 0;
    [loop] for (uint i=1; i<=min(16u,header.x); ++i) {
        uint4 op = program[2*i-1];
        float4 v;
        if (op.x == 0) v = asfloat(program[2*i]);
        else if (op.x == 1) {
            switch(op.y) {
            case 0: v = inputs.base; break;
            case 1: v = inputs.properties; break;
            case 2: v = inputs.emission; break;
            case 3: v = float4(inputs.uv,0,1); break;
            case 4: v = inputs.albedo; break;
            case 5: v = inputs.orm; break;
            case 6: v = inputs.detail; break;
            case 7: v = parameter; break;
            default: v = inputs.coverage; break;
            }
        } else {
            float4 x = r[op.y];
            if (op.x == 2) v = x+r[op.z];
            else if (op.x == 3) v = x*r[op.z];
            else if (op.x == 4) v = lerp(x,r[op.z],r[op.w]);
            else if (op.x == 5) v = x[op.z];
            else v = saturate(x);
        }
        r[i] = v;
    }
    uint4 o = (header.y >> uint4(0,8,16,24)) & 255u;
    if (o.x!=0) inputs.base = r[o.x];
    if (o.y!=0) inputs.properties = r[o.y];
    if (o.z!=0) inputs.emission = r[o.z];
    if (o.w!=0) inputs.coverage = saturate(r[o.w].r);
}
