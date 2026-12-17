#ifndef SAMPLING_HASH_INCLUDED
#define SAMPLING_HASH_INCLUDED
// Single-input XXHash32 permutation for cache addressing and visibility masks.
uint scalarHash32(uint key) {
    uint x=key+0x165667b1u;
    x=((x<<17)|(x>>15))*0x27d4eb2fu;
    x=(x^(x>>15))*0x85ebca77u;
    x=(x^(x>>13))*0xc2b2ae3du;
    return x^(x>>16);
}
#endif
