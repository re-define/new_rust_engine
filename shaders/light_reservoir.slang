// Previous-frame samples only guide this frame's proposal. Their visibility
// and RGB are never reused. The current CDF includes every boost in its PDF.
struct Reservoir {
    uint frame, key, normal, surface;
    float depth, weightSum, target, samples;
};
uint packLightNormal(float3 n) {
    uint2 v=uint2(round(saturate(octEncode(n)*0.5+0.5)*65535));
    return v.x|(v.y<<16);
}
float previousConfidence(Reservoir r,float3 n,float4 motion,uint frame) {
    if (r.frame+1!=frame || r.surface!=uint(motion.w) || r.samples<1 || r.target<=0 ||
        abs(r.depth-motion.z)>max(0.25,motion.z*0.055)) return 0;
    float3 old=octDecode(float2(uint2(r.normal,r.normal>>16)&65535u)*(2.0/65535.0)-1.0);
    return smoothstep(0.78,0.99,dot(n,old))*saturate(r.target*r.samples/max(r.weightSum,1e-8));
}

struct Reuse {
    uint2 keys;
    float2 confidence;
};
Reuse findHistory(GpuCamera cam, uint64_t address, float2 uv, float3 n, float4 motion, uint seed) {
    Reuse reuse=(Reuse)0;
    if (motion.z<=0 || (cam.camera_flags&CAMERA_FLAG_RESET_HISTORY)!=0) return reuse;
    float2 prev=uv-motion.xy+0.5*(cam.jitter_and_flags.xy-cam.previousJitter);
    if(any(prev<0)||any(prev>=1))return reuse;
    uint2 size=cam.screen_and_counts.xy;
    int2 grid=int2((size+7u)/8u);
    int2 tile=int2(prev*size)/8;
    uint d=mixBits(seed)&3;
    int2 adjacent=tile+((d&2)!=0 ? int2(1,0) : int2(0,1))*((d&1)!=0 ? 1 : -1);
    [unroll] for(uint j=0;j<2;j++){
        int2 t=j==0?tile:adjacent;
        if(any(t<0)||any(t>=grid))continue;
        Reservoir r=((Reservoir*)address)[t.y*grid.x+t.x];
        reuse.keys[j]=r.key;
        reuse.confidence[j]=previousConfidence(r,n,motion,cam.screen_and_counts.w)*(j==0?1.0:0.45);
    }
    return reuse;
}
float guidedMass(GpuLight l,Reuse reuse,float potential){
    uint key=lightKey(l);
    float w=(reuse.keys.x==key ? reuse.confidence.x:0)+(reuse.keys.y==key ? reuse.confidence.y:0);
    return potential*(1+min(w,1.2));
}
void addSample(inout Reservoir r,GpuLight light,float3 visible,float weight,uint seed) {
    float target=dot(max(visible,0.0),float3(0.2126,0.7152,0.0722));
    float normalized=target*weight;
    r.weightSum+=normalized;
    r.samples+=1;
    if (normalized>0 && unitSample(seed)*r.weightSum<normalized) {
        r.key=lightKey(light);
        r.target=target;
    }
}
