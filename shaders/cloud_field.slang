// Tile all octaves exactly so camera rebases do not introduce a seam.
float cloudRandom(int2 cell,int period) {
    uint2 a=uint2((cell%period+period)%period);
    // Decorrelate octaves. A zero hash at the tile origin otherwise
    // punches a clear hole through every layer at the same world position.
    uint h=(a.x*0x6c8e9cf5u)^(a.y*0x9e3779b9u)^(uint(period)*0x85ebca6bu)^0xb5297a4du;
    h^=h>>16; h*=0x7feb352du;
    h^=h>>15; h*=0x846ca68bu;
    return float((h^(h>>16))>>8)*(1.0/16777216.0);
}
float cloudNoise(float2 uv,int period) {
    float2 p=uv*period;
    int2 a=int2(floor(p));
    float2 f=frac(p);
    f=f*f*(3-2*f);
    return lerp(lerp(cloudRandom(a,period),cloudRandom(a+int2(1,0),period),f.x),
                lerp(cloudRandom(a+int2(0,1),period),cloudRandom(a+1,period),f.x),f.y);
}

[shader("compute")]
[numthreads(8,8,1)]
void cs_cloud_field(uint3 id:SV_DispatchThreadID) {
    if(id.x>=pc.width || id.y>=pc.height) return;
    GpuAtmosphereParams a=*(GpuAtmosphereParams*)pc.atmosphere_bda;
    float2 uv=(float2(id.xy)+0.5)/float2(pc.width,pc.height);
    float shape=0.55*cloudNoise(uv,5)+0.29*cloudNoise(uv,11)+0.16*cloudNoise(uv,23);
    float4 layers;
    [unroll] for(int i=0;i<4;++i) {
        float2 local=uv+float(i)*float2(0.008,-0.003);
        float detail=cloudNoise(local,39)*0.64+cloudNoise(local,87)*0.36;
        float threshold=lerp(0.88,0.13,a.cloud_layer.z);
        float fill=smoothstep(threshold-0.10,threshold+0.14,shape*0.75+detail*0.25);
        fill=lerp(fill,1.0,smoothstep(0.9,1.0,a.cloud_layer.z));
        layers[i]=fill*lerp(0.72,1.28,detail)*min(1.0,a.cloud_layer.z*8);
    }
    gStorageImages[pc.out_slot_u][id.xy]=layers;
}
