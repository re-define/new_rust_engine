// Logical surface, never an allocation per pixel. Raster writes a compact
// projection and secondary rays materialize only the fields they consume.
import material.material_ops;
import core.virtual_texture;

struct SurfaceData {
    float3 p, ng, n, tangent;
    float2 uv;
    float3 base, emission;
    float rough, metal, opacity;
    float transmission, anisotropy;
    uint material, shading;
};

float3 unitOr(float3 v, float3 fallback) {
    float len2 = dot(v,v);
    return len2 > 1e-14 ? v * rsqrt(len2) : fallback;
}

// Motion is relative to the display pixel center. Test the previous center
// in those coordinates too, or jitter invalidates the last row/column of
// swaying leaves. Histories with projection jitter check their own taps.
float3 displayMotion(float2 ndc, float2 jitter, float4 previousClip) {
    float w = previousClip.w;
    float2 previousCenter = previousClip.xy - jitter * w;
    if (w <= 1e-5 || w > 65504 || any(!isfinite(previousClip)) || any(abs(previousCenter) > w))
        return 0;
    return float3((ndc + jitter - previousClip.xy / w) * 0.5, w);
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
    s.anisotropy = m.coat.z;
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

float coverageValue(GpuMaterial m,uint index) {
    uint lane=(index>>2)&3u;
    uint word=uint(index<16?m.custom_vec1[lane]:m.parameter[lane]);
    return float((word>>(6u*(index&3u)))&63u)*(1.0/63.0);
}

// Bilinear interpolation on the dominant cube face. Shared edge samples
// keep the same answer when two components trade dominance.
float directionalCoverage(GpuMaterial m,float3 d) {
    float3 a=abs(d);
    float extent=max(a.x,max(a.y,a.z));
    float3 t=saturate(a/max(extent,1e-20));
    int3 step=select(d<0,int3(-1,-3,-9),int3(1,3,9));
    bool x=a.x==extent;
    bool y=!x && a.y==extent;
    int center=13+(x?step.x:(y?step.y:step.z));
    int u=x?step.y:step.x, v=x||y?step.z:step.y;
    float s=x?t.y:t.x, b=x||y?t.z:t.y;
    return lerp(lerp(coverageValue(m,center),coverageValue(m,center+u),s),
                lerp(coverageValue(m,center+v),coverageValue(m,center+v+u),s),b);
}

// Rigid, opaque trim over a constant emitter. Both hit paths interpolate
// toward the SAME area-weighted response. Depth, motion and silhouette
// still come from the actual hit. Return the emitted fraction for the GBuffer.
float filterCoverage(GpuMaterial m, float3x3 worldToLocal, float3 toEye, float diameter,
                     inout SurfaceData s) {
    float3 d=mul(worldToLocal,normalize(toEye));
    float scale2=dot(worldToLocal[0],worldToLocal[0])+dot(worldToLocal[1],worldToLocal[1])
                +dot(worldToLocal[2],worldToLocal[2]);
    // RMS of the two axes transverse to the ray. Do not use a grazing
    // triangle derivative, which can be enormous even when the trim is resolved.
    float local=diameter*sqrt(max(0.0,(scale2-dot(d,d))*0.5));
    float blend=smoothstep(0.20,0.82,local/m.custom_vec0.w);
    if(blend<=0) return 0;
    float fraction=directionalCoverage(m,d);
    bool backing=s.shading==SHADING_EMITTER;
    float resolved=1.0-blend;
    float le=(backing?resolved:0.0)+fraction*blend;
    float3 trim=float3(coverageValue(m,27),coverageValue(m,28),coverageValue(m,29));
    trim*=trim;
    float2 rm=float2(coverageValue(m,30),coverageValue(m,31));
    s.shading=SHADING_PBR;
    s.base=(backing?float3(0):s.base)*resolved+trim*((1.0-fraction)*blend);
    s.rough=(backing?1.0:s.rough)*resolved+rm.x*blend;
    s.metal=(backing?1.0:s.metal)*resolved+rm.y*blend;
    s.emission=m.custom_vec0.rgb*le;
    return le;
}
