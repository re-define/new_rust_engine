// Camera-relative light projection and receiver tests for all shadow stages.
import core.common;
import geometry.ndag;

// Orthographic projection keeps the footprint of a caster on the same
// light rays regardless of its depth. Inflate for receiver normal bias,
// PCF and bilinear filtering, then intersect complete rows of tile bits.
bool touchesFarReceiver(uint64_t wanted, GpuCamera cam, float3 center, float2 radius) {
    float2 uv = mul(cam.shadow_view_proj_far, float4(center, 1.0)).xy * 0.5 + 0.5;
    float2 pad = (radius + FAR_BIAS_MAX) / (2.0 * cam.shadow_cascade_params.y)
              + (FAR_PCF_RADIUS + 1.0) / float(FAR_SHADOW_RES);
    if (any(uv + pad < 0.0) || any(uv - pad > 1.0)) return false;
    uint2 lo = farReceiverTile(uv - pad);
    uint2 hi = farReceiverTile(uv + pad);
    uint* mask = ((uint*)wanted) + VSM_MASK_WORDS;
    for (uint w = lo.x >> 5u; w <= (hi.x >> 5u); ++w) {
        uint left = max(lo.x, w * 32u) - w * 32u;
        uint right = min(hi.x - w * 32u, 31u);
        uint columns = (0xffffffffu << left) & (0xffffffffu >> (31u - right));
        for (uint y = lo.y; y <= hi.y; ++y)
            if ((mask[y * (FAR_RECEIVER_SIDE / 32u) + w] & columns) != 0u) return true;
    }
    return false;
}

uint64_t coverage(GpuCamera cam, GpuVsmFrame f, uint level, float3 center, float2 radius) {
    if (level == VSM_LEVELS) {
        float2 uv = mul(cam.shadow_view_proj_far, float4(center, 1.0)).xy;
        return all(abs(uv) <= 1.0 + radius / cam.shadow_cascade_params.y) ? 1ull : 0ull;
    }
    float2 xy = mul(f.world_to_sun, float4(center + cam.camera_world_pos.xyz, 1.0)).xy;
    return vsmCoverage(f, level, xy, radius);
}

// These two orthographic raster passes use one sample at each texel centre.
// An entire thin meshlet can fit strictly between consecutive rows or columns.
// Project with the very same matrices as the mesh shader, including the page
// origin and the far cascade snap. A one-sixteenth texel guard leaves room
// for raster subpixel quantization. Touching the guard band always survives.
bool coversShadowSample(GpuCamera cam, GpuVsmFrame f, uint level, float3 center, float2 radius) {
    bool far = level == VSM_LEVELS;
    float width = far ? 2.0 * cam.shadow_cascade_params.y : vsmPageWidth(f, min(level, VSM_LEVELS - 1u));
    float density = (far ? float(FAR_SHADOW_RES) : float(VSM_PAGE_TEXELS)) / width;
    float2 halfSpan = (radius + 0.004) * density + 0.0625;
    if (all(halfSpan >= 0.5)) return true;
    float4x4 projection = cam.shadow_view_proj_far;
    if (!far) projection = vsmProjection(cam, f, level);
    float2 ndc = mul(projection, float4(center, 1.0)).xy;
    float size = far ? float(FAR_SHADOW_RES) : float(VSM_GRID_SIDE * VSM_PAGE_TEXELS);
    float2 pixel = (ndc + 1.0) * (0.5 * size);
    return all(abs(frac(pixel) - 0.5) <= halfSpan);
}

float shadowThreshold(GpuCamera cam, GpuVsmFrame f, uint level) {
    if (level == VSM_LEVELS) return cam.shadow_cascade_params.w;
    return
        cam.shadow_cascade_params.z * vsmPageWidth(f, level) / vsmPageWidth(f, 0u);
}

uint64_t viewPages(uint64_t* masks, uint level, uint offset) {
    if (level == VSM_LEVELS) return 1ull;
    return masks[level + offset];
}

uint casterViews(uint64_t* masks, GpuDrawInstance inst, uint retryMask) {
    uint views = 0u;
    if ((retryMask & 1u) != 0u && (instFlags(inst) & INST_FLAG_CAST_SHADOW_NEAR) != 0u) {
        [unroll] for (uint i=0u; i<VSM_LEVELS; ++i)
            if (masks[i] != 0ull) views |= 1u << i;
    }
    if ((retryMask & 2u) != 0u && (instFlags(inst) & INST_FLAG_CAST_SHADOW_FAR) != 0u)
        views |= 1u << VSM_LEVELS;
    return views;
}

uint visibleViews(GpuCamera cam, GpuVsmFrame f, uint64_t* masks, uint64_t wanted,
                  float4 sphere, uint views, float error, bool root) {
    uint active = 0u;
    for (uint bits=views; bits!=0u; bits&=bits-1u) {
        uint level = firstbitlow(bits);
        if (error<=shadowThreshold(cam,f,level)) continue;
        if (level==VSM_LEVELS && root && !touchesFarReceiver(wanted,cam,sphere.xyz,sphere.ww)) continue;
        if ((coverage(cam,f,level,sphere.xyz,sphere.ww) & viewPages(masks,level,0u))!=0ull)
            active |= 1u << level;
    }
    return active;
}
