// Input is scene-linear. Only the display transform calls exposeScene().
float3 finiteScene(float3 color) {
    return all(isfinite(color)) ? clamp(color,0.0,65504.0) : float3(0);
}
float3 exposeScene(float3 color,float ev) {
    return finiteScene(color)*exp2(clamp(ev,-32.0,32.0));
}

uint luminanceBin(float3 hdr) {
    float y=dot(finiteScene(hdr),float3(0.2126,0.7152,0.0722));
    // Bin zero is explicitly excluded. 63 useful bins cover 24 stops.
    if (y<0.000244140625) return 0u;
    return min(1u+uint(saturate((log2(y)+12.0)/24.0)*63.0),63u);
}
float binLogLuminance(uint bin) {
    return -12.0+(float(bin)-0.5)*(24.0/63.0);
}
float adaptTo(float previous, float target,float dt,bool reset) {
    if(reset || !isfinite(previous) || !isfinite(dt)) return target;
    float rate=target>previous ? 1.8 : 2.6;
    return lerp(previous,target,1-exp(-max(0.0,dt)*rate));
}

// A stochastic hit/miss or a jittered silhouette is weak evidence for a
// change in the reflected scene. A coherent change can still reject all
// history on a stationary surface in one frame. Reuse the existing 3x3
// footprint in perceptual space, before adding stationary edge slack.
float resolveChange(float alpha, float changeSum, float3 previous, float3 low, float3 high) {
    float3 residual = abs(previous - clamp(previous, low, high));
    float error = max(residual.x, max(residual.y, residual.z));
    float agreement = smoothstep(3.5, 7.5, changeSum);
    return saturate(alpha - 1.0) * agreement * smoothstep(0.035, 0.21, error);
}
