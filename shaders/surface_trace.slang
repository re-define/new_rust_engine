// Inputs and outputs use the same camera-relative frame as vis64.
bool projectUV(GpuCamera cam, float3 p, out uint2 px, out float2 uv) {
    float4 h = mul(cam.view_proj, float4(p,1));
    uv = h.xy / max(h.w, 1e-6) * 0.5 + 0.5;
    px = uint2(saturate(uv) * cam.screen_and_counts.xy);
    return h.w > 0 && all(uv >= 0) && all(uv < 1) && all(px < cam.screen_and_counts.xy);
}

bool projectPixel(GpuCamera cam, float3 p, out uint2 px) {
    float2 uv;
    return projectUV(cam,p,px,uv);
}

bool traceDepth(GpuCamera cam, uint64_t vis, float3 origin, float3 dir,
                float extent, uint steps, out float3 hit) {
    hit = 0;
    float stepSize = extent / steps;
    [loop] for (uint i=1; i<=steps; ++i) {
        float3 p = origin + dir * (stepSize * i);
        uint2 px;
        if (!projectPixel(cam,p,px)) break;
        float3 surface;
        if (!reconstructWorldPosFromVis64(cam,vis,px,cam.screen_and_counts.xy,surface)) continue;
        float delta = length(p) - length(surface);
        if (delta > 0.025 && delta < stepSize + 0.08) {
            hit = surface;
            return true;
        }
    }
    return false;
}
