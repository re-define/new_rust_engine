#ifndef SAMPLE_SEQUENCE_INCLUDED
#define SAMPLE_SEQUENCE_INCLUDED

// Digital shifts preserve a complete permutation in both dimensions.
// The first two dimensions of the base-two net use reversed bits and
// the binary Pascal matrix. All arithmetic stays exact for long runs.
uint2 samplePhase(uint frame) {
    uint f=frame&255u;
    uint y=f;
    y^=(y>>4u)&0x0fu;
    y^=(y>>2u)&0x33u;
    y^=(y>>1u)&0x55u;
    return uint2(reversebits(f),reversebits(y))>>24u;
}
uint4 blueRanks(uint table,uint2 cell) {
    return uint4(round(gTextures[table].Load(int3(cell&31u,0))*255.0));
}
float2 shiftedRanks(uint2 ranks,uint frame) {
    return (float2(ranks^samplePhase(frame))+0.5)/256.0;
}
float2 blueSample(uint table,uint2 cell,uint frame) {
    return shiftedRanks(blueRanks(table,cell).xy,frame);
}
#endif
