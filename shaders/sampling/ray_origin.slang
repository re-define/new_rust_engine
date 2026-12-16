#ifndef SAMPLING_RAY_ORIGIN
#define SAMPLING_RAY_ORIGIN
float3 offsetSurface(float3 p, float3 n, float3 l) {
    return p + n * (dot(n,l) > 0 ? 1 : -1) * clamp(length(p)*0.00015, 0.012, 0.15);
}
#endif
