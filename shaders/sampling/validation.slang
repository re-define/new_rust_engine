#ifndef SAMPLING_VALIDATION_INCLUDED
#define SAMPLING_VALIDATION_INCLUDED
uint historyNormal(float3 n,uint lights) {
    uint2 q=uint2(round(saturate(0.5*octEncode(n)+0.5)*511));
    return q.x|(q.y<<9)|(lights<<18);
}
float3 previousNormal(uint packed){
    return octDecode(float2(uint2(packed,packed>>9)&511u)*(2.0/511.0)-1.0);
}

// SPIR-V packing needs neither native half arithmetic nor int16.
uint packPair(float2 v) {
    return spirv_asm { result:$$uint = OpExtInst glsl450 PackHalf2x16 $v; };
}
float2 unpackPair(uint bits) {
    return spirv_asm { result:$$float2 = OpExtInst glsl450 UnpackHalf2x16 $bits; };
}
uint* pixelMeta(uint64_t pixels,GpuCamera cam) {
    return (uint*)(pixels+uint64_t(cam.screen_and_counts.x*cam.screen_and_counts.y)*16);
}
void stampSignal(GpuCamera cam,uint* meta,uint mode) {
    meta[0]=cam.screen_and_counts.w;
    meta[1]=asuint(cam.jitter_and_flags.x);
    meta[2]=asuint(cam.jitter_and_flags.y);
    meta[3]=mode;
}
bool validSignal(GpuCamera cam,uint* meta,uint mode) {
    if((cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0)return false;
    return meta[0]+1u==cam.screen_and_counts.w && meta[3]==mode
        && all(uint2(meta[1],meta[2])==asuint(cam.previousJitter));
}
void stampPixels(GpuCamera cam,uint64_t current,uint mode) {
    stampSignal(cam,pixelMeta(current,cam),mode);
}
bool validPixels(GpuCamera cam,uint64_t previous,uint mode) {
    if(previous==0)return false;
    return validSignal(cam,pixelMeta(previous,cam),mode);
}
uint packGuide(float z,float tag,uint age) {
    if(z<=0 || z>65504 || tag<=0 || age==0)return 0;
    return packPair(float2(z,0))|((uint(tag)-1u)<<16)|(min(age,31u)<<27);
}

// Motion stores unjittered current UV minus previous UV. The raster
// histories, unlike TAA's final image, still contain projection jitter.
float2 previousPixel(GpuCamera cam,float2 px,float4 motion) {
    return px+(0.5*(cam.jitter_and_flags.xy-cam.previousJitter)-motion.xy)*cam.screen_and_counts.xy;
}
float3 previousPosition(GpuCamera cam,float2 px,float z) {
    float2 ndc=(px+0.5)*2.0/cam.screen_and_counts.xy-1.0+cam.previousJitter;
    float3 x=cam.prev_view_proj[0].xyz,y=cam.prev_view_proj[1].xyz;
    return cam.previousEye.xyz+z*(cam.prev_view_proj[3].xyz+
        x*(ndc.x/max(dot(x,x),1e-6))+y*(ndc.y/max(dot(y,y),1e-6)));
}
struct HistoryPlane {
    float3 n;
    float z,tolerance,ray;
    float2 derivative,pixel;
    uint tag,lights;
};
HistoryPlane previousPlane(GpuCamera cam,float4 motion,float2 px,float3 n,uint lights) {
    HistoryPlane plane;
    plane.n=n;
    plane.z=motion.z;
    plane.lights=lights;
    plane.tag=uint(motion.w);
    plane.pixel=previousPixel(cam,px,motion);
    float2 size=float2(cam.screen_and_counts.xy);
    plane.tolerance=max(0.01,motion.z*(0.003+3.2/(abs(cam.proj[1][1])*size.y)));
    // Test the plane through the expected previous hit. A nearby tap on a
    // grazing surface can be many depth texels away.
    float3 rowX=cam.prev_view_proj[0].xyz,rowY=cam.prev_view_proj[1].xyz;
    float2 slope=float2(dot(n,rowX),dot(n,rowY))/max(float2(dot(rowX,rowX),dot(rowY,rowY)),1e-6);
    float2 ndc=(plane.pixel+0.5)*2.0/size-1.0+cam.previousJitter;
    plane.ray=dot(n,cam.prev_view_proj[3].xyz)+dot(slope,ndc);
    plane.derivative=slope*2.0/size;
    return plane;
}
// Reject invalid motion before converting to an integer tap or looking
// for a neighboring owner. A spatial tap must not rescue an off-screen
// receiver whose previous image contains no matching center.
bool canReproject(GpuCamera cam,HistoryPlane plane) {
    return (cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)==0 &&
        plane.z>0 && isfinite(plane.z) && plane.tag>0 && plane.tag<=2048 &&
        all(plane.pixel>=0) && all(plane.pixel<float2(cam.screen_and_counts.xy));
}
float compatible(HistoryPlane plane,uint2 guide,int2 tap) {
    uint count=guide.x>>27;
    if(count==0 || plane.z<=0 || ((guide.x>>16)&2047u)+1u!=plane.tag ||
       (guide.y>>18)!=plane.lights) return 0;
    float z=unpackPair(guide.x).x;
    float dz=z-plane.z;
    float error=dz*plane.ray+z*dot(plane.derivative,float2(tap)-plane.pixel);
    if(abs(dz)>max(plane.tolerance,0.1*plane.z) || abs(error)>plane.tolerance)return 0;
    return saturate(5.0*(dot(previousNormal(guide.y),plane.n)-0.80));
}
#endif
