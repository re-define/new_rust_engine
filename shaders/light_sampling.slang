// Stateless sample dimensions shared by shadows, local lights and GI.
uint mixBits(uint v) {
    v ^= v >> 16;
    v *= 0x7feb352du;
    v ^= v >> 15;
    v *= 0x846ca68bu;
    return v ^ (v >> 16);
}

float unitSample(uint seed) {
    return float(mixBits(seed) >> 8) * (1.0 / 16777216.0);
}

float3 diskDirection(float3 axis,float2 u) {
    float3 T = normalize(cross(axis, abs(axis.y) < 0.99 ? float3(0,1,0) : float3(1,0,0)));
    float phi = 6.2831853*u.x;
    return sqrt(u.y) * (T * cos(phi) + cross(axis,T) * sin(phi));
}

float3 sampleDisk(float3 axis,uint seed) {
    return diskDirection(axis,float2(unitSample(seed),unitSample(seed^0x2858a12du)));
}

float3 offsetSurface(float3 p, float3 n, float3 l) {
    return p + n * (dot(n,l) > 0 ? 1 : -1) * clamp(length(p)*0.00015, 0.012, 0.15);
}
