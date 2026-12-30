#include "lighting/world_cache/world_lights.slang"
#include "lighting/world_cache/world_path.slang"
#include "lighting/direct/light_visibility.slang"
#include "sampling/metrics.slang"
#include "sampling/reservoir.slang"

// The grid has already selected a uniform subset of the tail. Apply its
// inverse inclusion probability once, outside the perceptual target. The
// estimator reconstructs the linear sum using the selected light's target.
struct HitEmitter {
    uint id;
    float3 energy;
};
float3 localHitLighting(GpuCamera cam, uint64_t tlas,
        float3 p, float3 ng, float3 n, float3 diffuse, uint path) {
    int3 cell = int3(floor((p - gridOrigin(cam)) / float(WORLD_LIGHT_CELL)));
    bool inside = all(cell >= 0) && all(cell < WORLD_GRID);
    uint offset = worldCellIndex(clamp(cell, 0, WORLD_GRID - 1));
    uint* grid = (uint*)cam.world_light_grid;
    // Empty-cell fast path: `tail` is only incremented after all 4 anchor slots are populated,
    // so `firstKey == 0` guarantees 0 local candidates (skipping `tail` load, `pcg32`, and loop).
    uint firstKey = inside ? (grid[offset] & 4095u) : 0u;
    uint tail = (firstKey != 0u) ? grid[offset + WORLD_LIGHT_STRIDE - 1u] : 0u;
    uint count = (firstKey != 0u) ? (WORLD_LIGHT_ANCHORS + min(tail, WORLD_LIGHT_TAIL)) : 0u;
    bool shadows = (cam.camera_flags & CAMERA_FLAG_LOCAL_SHADOW) != 0;
    uint2 coord = worldVertexCoord(cam.screen_and_counts.xy, path);
    uint frame = cam.screen_and_counts.w;
    float lightPhase = (firstKey != 0u)
        ? pcg32(worldDimension(coord, frame, 0, WORLD_SELECT_LIGHT)).x
        : 0.0;
    float2 area = pcg16(worldDimension(coord, frame, 0, WORLD_AREA_SAMPLE)).xy;
    GpuLight* lights = (GpuLight*)cam.world_lights;
    Reservoir<HitEmitter> pick = (Reservoir<HitEmitter>)0;
    uint candidates = 0, shadowCandidates = 0;
    float3 result = 0;
    [loop] for (uint i = 0; i < count; i++) {
        uint key = (i == 0u) ? firstKey : (grid[offset + i] & 4095u);
        if (key == 0) break;
        ++candidates;
        GpuLight l = lights[key - 1];
        uint kind = uint(l.dir_and_type.w + 0.5);
        float3 d = localLightVector(l, kind, p);
        float d2 = dot(d, d);
        if (d2 < 1e-6 || d2 >= l.pos_and_range.w * l.pos_and_range.w) continue;
        float3 toward = d * rsqrt(d2);
        float k = saturate(dot(n, toward)) * localAttenuation(l, kind, d2) * lightAngularWeight(l, kind, toward);
        if (k <= 0) continue;
        float inv = i < WORLD_LIGHT_ANCHORS ? 1.0 : tailWeight(tail);
        float3 irradiance = l.color_and_power.rgb * (l.color_and_power.w * k);
        float mass = lightLuma(irradiance);
        if (mass <= 0) continue;
        shadowCandidates += uint(requiresVisibility(l, shadows));
        HitEmitter candidate = { key - 1, irradiance };
        pick.includeRemapped(candidate, mass, inv, lightPhase);
    }
    uint sunId = weather(cam).key_light;
    float3 sun = cam.shadow_direction_radius.xyz;
    if (sunId < cam.screen_and_counts.z) {
        float sunCos = saturate(dot(n, sun));
        if (sunCos > 0.0) {
            float3 energy = keyIlluminance(cam, p) * sunCos;
            HitEmitter sky = { ~0u, energy };
            pick.includeRemapped(sky, lightLuma(energy), 1.0, lightPhase);
        }
    }
    bool shadowSelected = false;
    if (pick.valid()) {
        // Unify sun + local shadow queries into ONE `indirectShadowRay` so mixed warps execute
        // a single converged hardware traversal instead of serializing two `RayQuery` branches.
        bool traceShadow = false;
        float3 sOrig = 0, sDir = 0;
        float sDist = 0, sMin = 0.003;
        if (pick.selected.id == ~0u) {
            if (sunId == cam.primary_shadow_light_idx && (cam.camera_flags & CAMERA_FLAG_SUN_SHADOW) != 0) {
                sDir = normalize(sun + cam.shadow_direction_radius.w * diskDirection(sun, area));
                sOrig = offsetSurface(p, ng, sDir);
                sDist = float(GI_TRACE_METRES);
                sMin = 0.003;
                traceShadow = true;
            }
        } else {
            GpuLight l = lights[pick.selected.id];
            shadowSelected = requiresVisibility(l, shadows);
            if (shadowSelected && tlas != 0) {
                VisibilityQuery q = lightQuery(l, p, ng, area);
                if (q.distance > 0.01) {
                    sOrig = q.origin;
                    sDir = q.direction;
                    sDist = q.distance;
                    sMin = 0.01;
                    traceShadow = true;
                }
            }
        }
        float visible = (traceShadow && indirectShadowRay(cam, tlas, sOrig, sDir, sDist, sMin)) ? 0.0 : 1.0;
        result += pick.selected.energy * (visible * pick.enumeratedWeight());
    }
    uint64_t feedback = viewFeedback(cam);
    incrementCounter(feedback, FB_HIT_RECEIVERS);
    accumulateCounter(feedback, FB_HIT_CANDIDATES, candidates);
    accumulateCounter(feedback, FB_HIT_OVERFLOW, tail > WORLD_LIGHT_TAIL ? 1u : 0u);
    accumulateCounter(feedback, FB_HIT_ELIGIBLE, shadowCandidates);
    accumulateCounter(feedback, FB_HIT_SELECTED, uint(shadowSelected));
    return diffuse * result / 3.14159265;
}

// Joint sun + local-emitter one-sample MIS lighting for secondary diffuse hits.
float3 diffuseHitLighting(GpuCamera cam, uint64_t tlas,
        float3 p, float3 ng, float3 n, float3 diffuse, float3 emission, uint path) {
    if (!any(diffuse > 0)) return emission;
    return emission + localHitLighting(cam, tlas, p, ng, n, diffuse, path);
}
