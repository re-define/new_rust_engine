#ifndef RADIANCE_WAVEFRONT_INCLUDED
#define RADIANCE_WAVEFRONT_INCLUDED

#include "sampling/dispatch_queue.slang"

// Packed metadata across wavefront RadianceTrace stages:
// bits 0..11: job (0..4095), bits 12..21: ray (0..1023),
// bit 22: fine, bit 23: front, bits 24..27: level, bit 28: fieldThin.
uint packRcJobRay(uint job, uint ray, bool fine, bool front, uint level, bool fieldThin) {
    static_assert(RC_MAX_UPDATES <= 4096 && RC_RAYS <= 1024 && RC_LEVELS <= 16,
        "RcPendingHit bit packing overflow");
    return (job & 4095u)
        | ((ray & 1023u) << 12)
        | (fine ? (1u << 22) : 0u)
        | (front ? (1u << 23) : 0u)
        | ((level & 15u) << 24)
        | (fieldThin ? (1u << 28) : 0u);
}

struct RcPendingHit {
    uint jobRay;
    float t;
    uint instance, cluster, primitive;
    float2 bary;
    float3 objRow0;
    float3 objRow1;
    float3 objRow2;
    uint _pad0, _pad1;
};

struct RcShadeJob {
    float3 p;
    uint jobRay;
    float3 ng;
    uint depthKey;
    float3 n;
    uint path;
    float3 diffuse;
    float3 emission;
};

RcPendingHit* rcPendingHits() {
    static_assert(sizeof(RcPendingHit) == STRIDE_RC_PENDING_HIT,
        "RcPendingHit stride differs from host allocation");
    return (RcPendingHit*)(pc.probes + 16);
}

RcShadeJob* rcShadeJobs() {
    static_assert(sizeof(RcShadeJob) == STRIDE_RC_SHADE_JOB,
        "RcShadeJob stride differs from host allocation");
    return (RcShadeJob*)(pc.brdf + 16);
}

void writeRcRaw(uint job, uint ray, bool fine, RcRay sample) {
    if (fine) {
        rcRaw(job)[ray] = sample;
    } else {
        [unroll] for (uint i = 0; i < 4; i++) {
            rcRaw(job)[rcLayout.child(ray, i)] = sample;
        }
    }
}

#endif
