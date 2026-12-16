// Preserve the receiver signature separately. An indirect light source can
// change even when depth, normal and motion are all unchanged.
uint historyLighting(GpuCamera cam,float3 p) {
    return mixBits(incidentKey(cam,p)^cam.surfaceEpoch)>>18;
}
uint historyNormal(float3 n,uint lights) {
    uint2 q=uint2(round(saturate(0.5*octEncode(n)+0.5)*511));
    return q.x|(q.y<<9)|(lights<<18);
}
float3 previousNormal(uint packed){
    return octDecode(float2(uint2(packed,packed>>9)&511u)*(2.0/511.0)-1.0);
}
