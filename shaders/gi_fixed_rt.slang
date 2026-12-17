// Same gather and surface models as gi_rt, specialized for a TLAS
// without alpha tests or interpreted graphs. Uniform tints, directional
// coverage, layered PBR, deformation and all texture filters still apply.
#define FIXED_OPAQUE_SURFACES 1
#include "gi_rt.slang"
