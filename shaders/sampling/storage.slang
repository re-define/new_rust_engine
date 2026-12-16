#ifndef SAMPLING_STORAGE_INCLUDED
#define SAMPLING_STORAGE_INCLUDED

// SPIR-V packing needs neither native half arithmetic nor int16.
uint packPair(float2 v) {
    return spirv_asm { result:$$uint = OpExtInst glsl450 PackHalf2x16 $v; };
}
float2 unpackPair(uint bits) {
    return spirv_asm { result:$$float2 = OpExtInst glsl450 UnpackHalf2x16 $bits; };
}

// A compact persistent sample needs W and M, not the previous target or
// running sum. Evaluate the candidate again at the receiving surface.
struct ResamplingWeight {
    float normalization;
    float count;
};

// Use the unit square as a common measure. Each consumer maps the selected
// phase to a direction at its own receiver. The map (and any cosine or
// solid-angle factor) must be evaluated at that receiver, never copied.
uint encodePhase(float2 phase) {
    uint2 p=min(uint2(saturate(phase)*65536.0),65535u);
    return p.x|(p.y<<16);
}
float2 decodePhase(uint word) {
    return (float2(uint2(word,word>>16)&65535u)+0.5)/65536.0;
}

struct PhaseHistory {
    uint phase,frame;
    ResamplingWeight weight;
    bool recent(uint now) {
        return frame+1==now && weight.count>0 && weight.normalization>0 &&
            isfinite(weight.normalization) && isfinite(weight.count);
    }
};

#endif
