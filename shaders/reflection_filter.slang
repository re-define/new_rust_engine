#pragma once

// A rough reflection cone may graze a bright emitter on only one tap.
// Use one weight per RGB sample, then renormalize. Equal HDR inputs pass
// through unchanged and no single channel is clipped independently.
float4 reflectionTap(float3 linear) {
    float weight = rcp(1.0 + 0.25 * lightLuma(linear));
    return float4(linear * weight, weight);
}

float3 reflectionCone(float3 center, float3 left, float3 right, float3 top, float3 bottom) {
    float4 sum = 2.0 * reflectionTap(center)
        + reflectionTap(left) + reflectionTap(right)
        + reflectionTap(top) + reflectionTap(bottom);
    return sum.rgb / sum.w;
}
