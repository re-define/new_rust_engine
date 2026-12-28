// =============================================================================
// Official UE Analytic SGGX Microflake Functions (`Engine/Shaders/Private/SGGX.ush`)
// =============================================================================
float sggxProjectedArea(float a2, float NoV) {
    return sqrt(max(NoV * NoV + a2 * (1.0 - NoV * NoV), 1e-6));
}

float sggxConvolve(float geo_a2, float mat_a2) {
    float geo_a = sqrt(max(geo_a2, 1e-6));
    float mat_a = sqrt(max(mat_a2, 1e-6));
    return (geo_a2 + geo_a * mat_a + mat_a2) / max(1.0 + geo_a * mat_a + geo_a2 * mat_a2, 1e-5);
}

float3x3 buildTangentBasis(float3 N) {
    float3 up = (abs(N.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    float3 T = normalize(cross(up, N));
    float3 B = cross(N, T);
    return float3x3(T, B, N);
}
