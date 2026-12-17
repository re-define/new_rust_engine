#ifndef SAMPLE_SEQUENCE_INCLUDED
#define SAMPLE_SEQUENCE_INCLUDED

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

// Three correlated state words from a coordinate and dimension. Keeping
// the two PCG output variants explicit prevents using low bits of pcg16.
uint3 pcgRound(uint3 v) {
    [unroll]for(uint k=0;k<3;k++)v[k]+=v[(k+1)%3]*v[(k+2)%3];
    return v;
}
uint3 pcgCoordinates(uint3 address) {
    return pcgRound(address*1664525u+1013904223u);
}
float3 pcg16(uint3 address) {
    return float3(pcgRound(pcgCoordinates(address))>>16u)/65536.0;
}
float3 pcg32(uint3 address) {
    uint3 state=pcgCoordinates(address);
    return float3(pcgRound(state^(state>>16u))>>8u)/16777216.0;
}

// Shirley-Chiu square-to-disk mapping. The signed radius covers the
// opposite sector without another branch at the negative axes.
float2 concentricDisk(float2 u) {
    float2 q=u*2.0-1.0;
    bool x=abs(q.x)>abs(q.y);
    float r=x?q.x:q.y;
    if(r==0)return 0;
    float angle=0.7853981634*(x?q.y/r:2.0-q.x/r);
    return r*float2(cos(angle),sin(angle));
}
float2 hammersley16(uint index,uint count,uint2 scramble) {
    float x=frac(float(index)/count+float(scramble.x)/65536.0);
    float y=float((reversebits(index)>>16u)^scramble.y)/65536.0;
    return float2(x,y);
}

float3 cosineConcentric(float3 axis,float2 u) {
    float2 disk=concentricDisk(u);
    float3 tangent=normalize(cross(axis,abs(axis.y)<0.99?float3(0,1,0):float3(1,0,0)));
    return tangent*disk.x+cross(axis,tangent)*disk.y+axis*sqrt(saturate(1.0-dot(disk,disk)));
}
float3 diskDirection(float3 axis,float2 u) {
    float3 T = normalize(cross(axis, abs(axis.y) < 0.99 ? float3(0,1,0) : float3(1,0,0)));
    float phi = 6.2831853*u.x;
    return sqrt(u.y) * (T * cos(phi) + cross(axis,T) * sin(phi));
}

float3 sampleDisk(float3 axis,uint seed) {
    return diskDirection(axis,float2(unitSample(seed),unitSample(seed^0x2858a12du)));
}

float3 cosineDirection(float3 n, uint seed) {
    float3 disk = sampleDisk(n,seed);
    return disk + n * sqrt(saturate(1-dot(disk,disk)));
}

// Interleaved gradient noise with a per-frame shift. Limit the phase
// before conversion so moving the camera after long idle runs keeps
// sub-pixel precision.
float interleavedGradient(uint2 pixel,uint frame) {
    float2 q=float2(pixel)+float(frame&63u)*float2(47,17)*0.695;
    return frac(frac(dot(q,float2(0.06711056,0.00583715)))*52.9829189);
}

// First two Sobol dimensions in binary index order. The second uses
// the binary Pascal matrix. An XOR scramble preserves the digital net.
uint2 sobolBits(uint index) {
    uint y=index;
    y^=y>>16;
    y^=(y>>8)&0x00ff00ffu;
    y^=(y>>4)&0x0f0f0f0fu;
    y^=(y>>2)&0x33333333u;
    y^=(y>>1)&0x55555555u;
    return uint2(reversebits(index),reversebits(y));
}
struct SampleSequence {
    uint index,seed;
    // Absolute dimensions keep the sequence stable across skipped branches.
    float2 sobol(uint dimension) {
        uint salt=seed^(0x9e3779b9u*dimension);
        uint2 scramble=uint2(mixBits(salt),mixBits(salt^0x2858a12du));
        return (float2((sobolBits(index)^scramble)>>9)+0.5)/8388608.0;
    }
    float random(uint dimension) {
        return unitSample(seed^mixBits(index+0x9e3779b9u*dimension));
    }
};
// Only the first count lanes are consumed. A reduced budget still spans
// the entire CDF, including the last light.
float4 stratified4(float phase,uint count=4) {
    return min((float4(0,1,2,3)+phase)/float(count),asfloat(0x3f7fffffu));
}
uint2 samplePhase(uint frame) {
    // The tiled rank texture has eight bits per dimension.
    return sobolBits(frame&255u)>>24u;
}
// A fixed slice keeps receiver positions stable. Direction and proposal
// samples advance through the periodic 2D vector field.
uint2 noiseTile(uint2 cell,uint frame) {
    uint2 tile=uint2(frame,frame/NOISE_FRAMES_PER_ROW)%NOISE_FRAMES_PER_ROW;
    return tile*NOISE_TILE_SIDE+cell%NOISE_TILE_SIDE;
}
uint2 blueRanks(uint table,uint2 cell,uint frame) {
    return uint2(round(gTextures[table].Load(int3(noiseTile(cell,frame),0)).xy*255.0));
}
// Keep the static jitter independent of the first dynamic sample at this cell.
uint2 fixedRanks(uint table,uint2 cell) {
    return blueRanks(table,cell+NOISE_TILE_SIDE/2,0);
}
float2 shiftedRanks(uint2 ranks,uint frame) {
    return (float2(ranks^samplePhase(frame))+0.5)/256.0;
}
float blueScalar(uint table,uint2 cell,uint frame) {
    float2 bytes=round(gTextures[table].Load(int3(noiseTile(cell,frame),0)).zw*255.0);
    return (dot(bytes,float2(256,1))+0.5)/65536.;
}
float2 blueSample(uint table,uint2 cell,uint frame) {
    return (float2(blueRanks(table,cell,frame))+0.5)/256.0;
}
#endif
