// Logical surface, never an allocation per pixel. Raster writes a compact
// projection and secondary rays materialize only the fields they consume.
import material_ops;
import virtual_texture;

struct SurfaceData {
    float3 p, ng, n, tangent;
    float2 uv;
    float3 base, emission;
    float rough, metal, opacity;
    float transmission, coat, anisotropy, ior;
    uint material, shading;
};

float3 unitOr(float3 v, float3 fallback) {
    float len2 = dot(v,v);
    return len2 > 1e-14 ? v * rsqrt(len2) : fallback;
}

SurfaceData baseSurface(GpuMaterial m, uint slot, float4 tint) {
    SurfaceData s = (SurfaceData)0;
    s.shading = uint(m.pbr_params.w);
    s.material = slot;
    s.base = m.base_color.rgb * tint.rgb;
    s.emission = max(0.0,m.emissive_and_coat.rgb);
    s.rough = clamp(m.pbr_params.y,0.08,0.98);
    s.metal = saturate(m.pbr_params.x);
    s.opacity = saturate(m.base_color.w * tint.w);
    s.coat = m.coat.x;
    s.anisotropy = m.coat.z;
    s.ior = m.coat.w;
    s.transmission = m.medium.x;
    return s;
}

void finishSurface(inout SurfaceData s, float wet) {
    if (s.shading == SHADING_EMITTER) {
        s.emission = max(s.base,s.emission);
    } else if ((s.shading == SHADING_PBR || s.shading == SHADING_TOON) && any(s.emission > 0.05)) {
        s.emission += s.base*0.25;
        s.shading = SHADING_EMITTER;
    }
    if (wet > 0.001 && s.shading != SHADING_EMITTER && s.shading != SHADING_WATER) {
        s.base *= lerp(1.0,0.65,wet);
        s.rough = lerp(s.rough,0.14,wet*0.75);
    }
}

float3 diffuseResponse(SurfaceData s) {
    return s.shading == SHADING_EMITTER ? 0.0 : saturate(s.base)*(1-s.metal)*(1-s.transmission);
}
