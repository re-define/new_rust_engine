#include "weather.slang"

float hgPhase(float cos_t, float g) {
    float g2 = g * g;
    float d = max(1.0 + g2 - 2.0 * g * cos_t, 1e-3);
    return (1.0 - g2) / (4.0 * 3.14159265 * pow(d, 1.5));
}

float hash31(int3 p) {
    uint3 q = uint3(p) * uint3(1597334677u, 3812015801u, 2798796415u);
    uint n = (q.x ^ q.y ^ q.z) * 1597334677u;
    n = (n ^ (n >> 16u)) * 0x45d9f3bu;
    n ^= (n >> 16u);
    return float(n & 0x00FFFFFFu) * (1.0 / 16777216.0);
}

float vnoise3(float3 p) {
    float3 fl = floor(p);
    int3 i = int3(fl);
    float3 f = saturate(p - fl);
    f = f * f * (3.0 - 2.0 * f);
    float n000 = hash31(i + int3(0, 0, 0));
    float n100 = hash31(i + int3(1, 0, 0));
    float n010 = hash31(i + int3(0, 1, 0));
    float n110 = hash31(i + int3(1, 1, 0));
    float n001 = hash31(i + int3(0, 0, 1));
    float n101 = hash31(i + int3(1, 0, 1));
    float n011 = hash31(i + int3(0, 1, 1));
    float n111 = hash31(i + int3(1, 1, 1));
    float nx00 = lerp(n000, n100, f.x);
    float nx10 = lerp(n010, n110, f.x);
    float nx01 = lerp(n001, n101, f.x);
    float nx11 = lerp(n011, n111, f.x);
    return lerp(lerp(nx00, nx10, f.y), lerp(nx01, nx11, f.y), f.z);
}

// Front-to-back transfer through one segment. RGB is the light added
// by the segment, alpha is the fraction remaining from its far endpoint.
float4 airTransfer(float3 source,float opticalDepth) {
    float t=exp(-max(0.0,opticalDepth));
    return float4(source*(1-t),t);
}
float3 throughAir(float4 m,float3 behind) {
    return m.rgb+m.a*behind;
}
float4 appendAir(float4 nearPart,float4 farPart) {
    return float4(throughAir(nearPart,farPart.rgb),nearPart.a*farPart.a);
}

float fogDensity(GpuCamera cam,float3 p) {
    GpuAtmosphereParams a=weather(cam);
    float3 world=cam.camera_world_pos.xyz+p;
    float density=heightExtinction(a,world.y);
    float mist=a.mist_density_and_globals.x;
    if(mist>1e-6) {
        float4 limits=a.mist_band_params;
        float t=(world.y-limits.x)/max(limits.y,1.0);
        float band=exp(-t*t)*smoothstep(limits.z,max(limits.w,limits.z+1.0),length(p));
        if(band>0.001) {
            float time=cam.camera_world_pos.w;
            float noise=vnoise3(world*float3(0.0038,0.011,0.0038)+float3(time*0.012,0,-time*0.008));
            density+=saturate((noise-0.52)*3.0)*band*mist;
        }
    }
    return density;
}

float3 fogSource(GpuCamera cam,float3 p,float3 dir,float keyVisibility) {
    GpuAtmosphereParams a=weather(cam);
    float phase=hgPhase(dot(dir,cam.shadow_direction_radius.xyz),clamp(a.mist_density_and_globals.w,-0.9,0.9));
    float3 ambient=max(((float4*)cam.skySh)[0].rgb*0.282095,0.0);
    return (ambient+keyIlluminance(cam,p)*phase*keyVisibility)*saturate(a.fog_albedo_and_aerial.rgb);
}

// Secondary legs do not sample the camera froxel atlas. Its accumulated
// camera path would count the fog in front of the receiver a second time.
float4 secondaryAir(GpuCamera cam,float3 start,float3 end) {
    GpuAtmosphereParams a=weather(cam);
    float3 d=end-start;
    float len=length(d);
    if(a.mist_density_and_globals.z<=0.5 || len<=1e-5) return float4(0,0,0,1);
    float3 dir=d/len;
    float dist=min(len,a.fog_extent.z);
    float3 mid=start+dir*(dist*0.5);
    float depth=dist*fogDensity(cam,mid);
    if(depth<1e-5) return float4(0,0,0,1);
    return airTransfer(fogSource(cam,mid,dir,1),depth);
}
