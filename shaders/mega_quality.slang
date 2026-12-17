#ifndef MEGA_LIGHTS_QUALITY_INCLUDED
#define MEGA_LIGHTS_QUALITY_INCLUDED
#include "sampling/distribution.slang"

// One immutable project calibration. These correspond to LightCulling,
// GuideByHistory, MaxShadingWeight and Spatial scalars, not history modes.
// Thresholds are in pre-exposed luminance. The caps apply to each draw
// before identical samples are combined and divided by the sample count.
struct MegaLightsQuality {
    float minSampleWeight;
    float2 hiddenPdf;         // valid receiver / disocclusion
    float2 maxShadingWeight;  // predicted visible / predicted hidden
    float2 disocclusionScale; // diffuse / specular
    uint spatialSamples;

    float falloff(float y) {
        float t=minSampleWeight/max(y,minSampleWeight);
        float fade=1-t*t*t*t;
        return fade*fade;
    }
    float mass(float y,bool visible,bool validHistory) {
        float weight=logImportance(y*falloff(y));
        return weight*(visible?1.0:(validHistory?hiddenPdf.x:hiddenPdf.y));
    }
    float shadingWeight(float inversePdf,bool visible) {
        return min(inversePdf,visible?maxShadingWeight.x:maxShadingWeight.y);
    }
};

// Preserve weak highlights and the energy of crowded, similarly powered
// banks of emitters. Let newly uncovered tiles explore the hidden set.
// The spatial budget is spent only where variance enables a lobe.
static const MegaLightsQuality MEGA_QUALITY={
    0.00005, float2(0.25,0.6), float2(2048.,512.), float2(8.,4.), 20
};
#endif
