// UE6 Niagara GPU Compute Simulator (`cs_reset`, `cs_spawn`, `cs_simulate`)
// Runs on AsyncCompute with zero CPU readback; outputs GPU-driven `VkDrawIndirectCommand`s!
import common;
#include "niagara_common.slang"

struct NiagaraSimPush {
    uint64_t particles_bda;
    uint64_t state_bda;
    uint64_t emitters_bda;
    uint64_t spawns_bda;
    uint64_t alive_alpha_bda;
    uint64_t alive_add_bda;
    uint64_t alive_alpha_unsorted_bda;
    uint64_t alpha_buckets_bda;
    float3   cam_shift;
    float    dt;
    float    time_s;
    uint     spawn_count;
    uint     emitter_count;
    uint     pad0;
};

[[vk::push_constant]] ConstantBuffer<NiagaraSimPush> pc;

// Smooth 3D value noise & analytic finite-difference Curl Noise for organic turbulence.
float hash31(float3 p) {
    p = frac(p * 0.1031);
    p += dot(p, p.yzx + 33.33);
    return frac((p.x + p.y) * p.z);
}

float noise3(float3 x) {
    float3 i = floor(x);
    float3 f = frac(x);
    f = f * f * (3.0 - 2.0 * f);
    float n000 = hash31(i + float3(0, 0, 0));
    float n100 = hash31(i + float3(1, 0, 0));
    float n010 = hash31(i + float3(0, 1, 0));
    float n110 = hash31(i + float3(1, 1, 0));
    float n001 = hash31(i + float3(0, 0, 1));
    float n101 = hash31(i + float3(1, 0, 1));
    float n011 = hash31(i + float3(0, 1, 1));
    float n111 = hash31(i + float3(1, 1, 1));
    float nx00 = lerp(n000, n100, f.x);
    float nx10 = lerp(n010, n110, f.x);
    float nx01 = lerp(n001, n101, f.x);
    float nx11 = lerp(n011, n111, f.x);
    float nxy0 = lerp(nx00, nx10, f.y);
    float nxy1 = lerp(nx01, nx11, f.y);
    return lerp(nxy0, nxy1, f.z) * 2.0 - 1.0;
}

float3 potential3(float3 p) {
    return float3(
        noise3(p),
        noise3(p + float3(19.19, 47.31, 11.73)),
        noise3(p + float3(73.13, 29.41, 61.17))
    );
}

float3 curlNoise3(float3 p) {
    const float e = 0.08;
    float3 dx = (potential3(p + float3(e, 0, 0)) - potential3(p - float3(e, 0, 0))) / (2.0 * e);
    float3 dy = (potential3(p + float3(0, e, 0)) - potential3(p - float3(0, e, 0))) / (2.0 * e);
    float3 dz = (potential3(p + float3(0, 0, e)) - potential3(p - float3(0, 0, e))) / (2.0 * e);
    return float3(dy.z - dz.y, dz.x - dx.z, dx.y - dy.x);
}

float3 randomUnitDir(inout uint s) {
    float z = vfxRand01(s) * 2.0 - 1.0;
    float a = vfxRand01(s) * 6.2831853;
    float r = sqrt(max(0.0, 1.0 - z * z));
    return float3(r * cos(a), z, r * sin(a));
}

float3 sampleConeDir(float3 axis, float maxAngle, inout uint s) {
    float3 w = normalize(length(axis) > 1e-4 ? axis : float3(0, 1, 0));
    float3 up = abs(w.y) > 0.9 ? float3(1, 0, 0) : float3(0, 1, 0);
    float3 u = normalize(cross(up, w));
    float3 v = cross(w, u);
    float cosMax = cos(clamp(maxAngle, 0.0, 3.14159));
    float cosTheta = lerp(cosMax, 1.0, vfxRand01(s));
    float sinTheta = sqrt(max(0.0, 1.0 - cosTheta * cosTheta));
    float phi = vfxRand01(s) * 6.2831853;
    return normalize(u * (cos(phi) * sinTheta) + v * (sin(phi) * sinTheta) + w * cosTheta);
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_reset(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
        hdr->ring_cursor = 0u;
        hdr->draw_alpha.vertex_count = 6u;
        hdr->draw_alpha.instance_count = 0u;
        hdr->draw_alpha.first_vertex = 0u;
        hdr->draw_alpha.first_instance = 0u;
        hdr->draw_additive.vertex_count = 6u;
        hdr->draw_additive.instance_count = 0u;
        hdr->draw_additive.first_vertex = 0u;
        hdr->draw_additive.first_instance = 0u;
        hdr->alpha_scatter_dispatch[0] = 0u;
        hdr->alpha_scatter_dispatch[1] = 1u;
        hdr->alpha_scatter_dispatch[2] = 1u;
        hdr->alpha_scatter_dispatch[3] = 0u;
    }
    if (id.x >= VFX_MAX_PARTICLES) return;
    GpuVfxParticle* pool = (GpuVfxParticle*)pc.particles_bda;
    pool[id.x].pos_age = float4(0.0, 0.0, 0.0, -1.0);
}

// One workgroup per spawn batch; loops if count > 64.
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_spawn(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    if (group.x >= pc.spawn_count) return;
    GpuVfxSpawnBatch b = ((GpuVfxSpawnBatch*)pc.spawns_bda)[group.x];
    uint emIdx = b.header.x;
    uint count = b.header.y;
    if (emIdx >= pc.emitter_count || count == 0u) return;

    GpuVfxEmitterDesc em = ((GpuVfxEmitterDesc*)pc.emitters_bda)[emIdx];
    GpuVfxParticle* pool = (GpuVfxParticle*)pc.particles_bda;
    VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;

    uint baseSeed = asuint(b.tint_seed.w) ^ (group.x * 2654435761u);
    uint shapeKind = b.header.z;
    uint velKind = b.header.w;
    bool isLocal = (em.render_flags.w & 2u) != 0u;
    bool isStateless = (em.render_flags.w & 4u) != 0u;
    uint emitterUid = asuint(em.pad0.x) & 0xFFFFu;

    for (uint i = lane; i < count; i += 64u) {
        uint slot;
        InterlockedAdd(hdr->ring_cursor, 1u, slot);
        slot &= (VFX_MAX_PARTICLES - 1u);

        uint s = isStateless
            ? vfxHash(baseSeed ^ (i * 2246822519u))
            : vfxHash(baseSeed ^ (i * 2246822519u) ^ (slot * 3266489917u));
        float3 localOff = float3(0.0);

        if (shapeKind == 1u) {
            // Sphere
            float3 d = randomUnitDir(s);
            float rad = b.shape_a.w * (b.shape_b.w > 0.5 ? 1.0 : pow(vfxRand01(s), 0.3333));
            localOff = d * rad;
        } else if (shapeKind == 2u) {
            // Ring in XZ (rotated by emitter quaternion only in world space)
            float ang = vfxRand01(s) * 6.2831853;
            float r = b.shape_a.w + (vfxRand01(s) * 2.0 - 1.0) * b.shape_b.w;
            float y = (vfxRand01(s) * 2.0 - 1.0) * b.shape_b.w * 0.35;
            float3 ringPt = float3(cos(ang) * r, y, sin(ang) * r);
            localOff = isLocal ? ringPt : quatRotate(em.rotation, ringPt);
        } else if (shapeKind == 3u) {
            // Cone volume
            float h = vfxRand01(s);
            float ang = vfxRand01(s) * 6.2831853;
            float r = sqrt(vfxRand01(s)) * b.shape_a.w * h;
            float3 conePt = float3(cos(ang) * r, h * b.shape_a.y, sin(ang) * r);
            localOff = isLocal ? conePt : quatRotate(em.rotation, conePt);
        } else if (shapeKind == 4u) {
            // Box
            float3 u = float3(vfxRand01(s), vfxRand01(s), vfxRand01(s)) * 2.0 - 1.0;
            localOff = isLocal ? (u * b.shape_a.xyz) : quatRotate(em.rotation, u * b.shape_a.xyz);
        } else if (shapeKind == 5u) {
            // LineSegment (world-rotated on CPU for world space, local for local space)
            localOff = lerp(b.shape_b.xyz, b.shape_a.xyz, vfxRand01(s));
        }

        float3 pos = isLocal ? localOff : (em.origin_scale.xyz + localOff);
        float speed = lerp(b.speed_life.x, b.speed_life.y, vfxRand01(s));
        float3 vel = float3(0.0);

        if (velKind == 0u) {
            // Radial outward from emitter origin
            float3 radial = length(localOff) > 1e-4 ? normalize(localOff) : randomUnitDir(s);
            vel = radial * speed;
        } else if (velKind == 1u || velKind == 2u) {
            // Directional / Cone
            vel = sampleConeDir(b.vel_dir_spread.xyz, b.vel_dir_spread.w, s) * speed;
        } else if (velKind == 3u) {
            // Tangential vortex swirl + upward boost
            float3 axis = normalize(length(b.vel_dir_spread.xyz) > 1e-4 ? b.vel_dir_spread.xyz : float3(0, 1, 0));
            float3 tang = cross(axis, localOff);
            tang = length(tang) > 1e-4 ? normalize(tang) : randomUnitDir(s);
            vel = tang * speed + axis * b.vel_dir_spread.w;
        }

        float life = max(0.04, lerp(b.speed_life.z, b.speed_life.w, vfxRand01(s)));
        float size = max(0.005, lerp(b.size_rot.x, b.size_rot.y, vfxRand01(s)));
        float rotSpeed = lerp(b.size_rot.z, b.size_rot.w, vfxRand01(s));
        float initAngle = (em.render_flags.z == VFX_ALIGN_EMITTER) ? 0.0 : (vfxRand01(s) * 6.2831853);

        float3 tint = b.tint_seed.xyz;
        float4 c0 = float4(em.color_stops[0].rgb * tint, em.color_stops[0].a);
        float4 c1 = float4(em.color_stops[1].rgb * tint, em.color_stops[1].a);
        float4 c2 = float4(em.color_stops[2].rgb * tint, em.color_stops[2].a);
        float4 c3 = float4(em.color_stops[3].rgb * tint, em.color_stops[3].a);

        // Preserve signed vortex strength around Y (positive or negative spin)
        float vortexSign = em.vortex_axis_strength.y < 0.0 ? -1.0 : 1.0;

        GpuVfxParticle p;
        p.pos_age          = float4(pos, 0.0001);
        p.vel_life         = float4(vel, life);
        p.size_rot         = float4(size, initAngle, rotSpeed, em.bounce_render.z);
        p.size_stops       = em.size_stops;
        p.color_01         = uint4(packHalf4(c0), packHalf4(c1));
        p.color_23         = uint4(packHalf4(c2), packHalf4(c3));
        p.gravity_drag     = em.gravity_drag;
        p.curl_ground      = em.curl_ground;
        p.vortex_origin    = float4(em.origin_scale.xyz, em.vortex_axis_strength.w * vortexSign);
        p.attractor_params = em.attractor_pos_strength;
        p.orient_quat      = em.rotation;
        p.render_misc      = float4(em.bounce_render.x, em.bounce_render.y, em.extra.z, em.extra.w);
        uint packedFlags   = (em.render_flags.x & 0xFFu)
                           | ((em.render_flags.y & 0xFu) << 8u)
                           | ((em.render_flags.z & 0xFu) << 12u)
                           | ((em.render_flags.w & 0x7u) << 16u)
                           | ((emIdx & 0xFFu) << 20u);
        uint packedSeedUid = (s & 0xFFFFu) | (emitterUid << 16u);
        p.flags_seed       = uint4(packedFlags, packedSeedUid, asuint(em.extra.x), asuint(em.bounce_render.w));
        pool[slot] = p;
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_clear_indirect(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
        hdr->draw_alpha.vertex_count = 6u;
        hdr->draw_alpha.instance_count = 0u;
        hdr->draw_alpha.first_vertex = 0u;
        hdr->draw_alpha.first_instance = 0u;
        hdr->draw_additive.vertex_count = 6u;
        hdr->draw_additive.instance_count = 0u;
        hdr->draw_additive.first_vertex = 0u;
        hdr->draw_additive.first_instance = 0u;
        hdr->alpha_scatter_dispatch[0] = 0u;
        hdr->alpha_scatter_dispatch[1] = 1u;
        hdr->alpha_scatter_dispatch[2] = 1u;
        hdr->alpha_scatter_dispatch[3] = 0u;
    }
    if (id.x < VFX_ALPHA_DEPTH_BUCKETS) {
        VfxAlphaBuckets* buckets = (VfxAlphaBuckets*)pc.alpha_buckets_bda;
        buckets->counts[id.x] = 0u;
        buckets->offsets[id.x] = 0u;
    }
}

// Integrate all 65,536 GPU particles in parallel, apply LWC camera shift, SimSpace::Local live
// emitter tracking, CurlNoise, Vortex, PointAttractor & Ground Bounce, and bin alpha particles
// into 256 logarithmic back-to-front depth buckets for O(N) flicker-free sorting!
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_simulate(uint3 id : SV_DispatchThreadID) {
    uint idx = id.x;
    if (idx >= VFX_MAX_PARTICLES) return;

    GpuVfxParticle* pool = (GpuVfxParticle*)pc.particles_bda;
    GpuVfxParticle p = pool[idx];
    if (p.pos_age.w < 0.0) return;

    float dt = pc.dt;
    float age = p.pos_age.w + dt;
    float life = max(p.vel_life.w, 0.01);
    if (age >= life) {
        pool[idx].pos_age.w = -1.0;
        return;
    }

    uint flags = p.flags_seed.x;
    bool isLocal = (flags & VFX_FLAG_LOCAL_SPACE) != 0u;
    bool isStateless = (flags & VFX_FLAG_STATELESS) != 0u;

    float3 pos;
    float3 vortexOrigin;
    float3 attractorPos;
    float  groundY = p.curl_ground.w + pc.cam_shift.y;

    if (isLocal) {
        pos = p.pos_age.xyz;
        vortexOrigin = p.vortex_origin.xyz + pc.cam_shift;
        attractorPos = p.attractor_params.xyz;
        uint uid = (p.flags_seed.y >> 16u) & 0xFFFFu;
        if (uid != 0u && pc.emitter_count > 0u) {
            GpuVfxEmitterDesc* emitters = (GpuVfxEmitterDesc*)pc.emitters_bda;
            uint hint = (flags >> 20u) & 0xFFu;
            uint matched = 0xFFFFFFFFu;
            if (hint < pc.emitter_count && (asuint(emitters[hint].pad0.x) & 0xFFFFu) == uid) {
                matched = hint;
            } else {
                for (uint ei = 0u; ei < pc.emitter_count; ++ei) {
                    if ((asuint(emitters[ei].pad0.x) & 0xFFFFu) == uid) {
                        matched = ei;
                        break;
                    }
                }
            }
            if (matched != 0xFFFFFFFFu) {
                vortexOrigin = emitters[matched].origin_scale.xyz;
                p.orient_quat = emitters[matched].rotation;
                p.flags_seed.x = (flags & ~(0xFFu << 20u)) | ((matched & 0xFFu) << 20u);
            }
        }
    } else {
        // LWC camera-relative recentering keeps every world-space particle rock-steady during orbit!
        pos = p.pos_age.xyz + pc.cam_shift;
        vortexOrigin = p.vortex_origin.xyz + pc.cam_shift;
        attractorPos = p.attractor_params.xyz + pc.cam_shift;
    }

    float3 vel = p.vel_life.xyz;
    float3 acc = p.gravity_drag.xyz;

    if (isStateless) {
        // Deterministic analytic kinematic step (no stochastic turbulence drift).
        pos += vel * dt + acc * (0.5 * dt * dt);
        vel += acc * dt;
        float drag = max(p.gravity_drag.w, 0.0);
        if (drag > 1e-4) {
            vel *= exp(-drag * dt);
        }
    } else {
        // 1. Curl Noise Turbulence
        if (p.curl_ground.x > 1e-4) {
            float3 np = pos * p.curl_ground.y + float3(0.0, pc.time_s * p.curl_ground.z, pc.time_s * 0.37);
            acc += curlNoise3(np) * p.curl_ground.x;
        }

        // 2. Vortex Swirl around Y axis
        float vortexStr = p.vortex_origin.w;
        if (abs(vortexStr) > 1e-4) {
            float3 toP = isLocal ? pos : (pos - vortexOrigin);
            float2 horiz = float2(toP.x, toP.z);
            float r = max(length(horiz), 0.15);
            float3 tang = float3(-horiz.y / r, 0.0, horiz.x / r);
            float3 inward = float3(-horiz.x / r, 0.0, -horiz.y / r);
            float pullIn = asfloat(p.flags_seed.z);
            acc += tang * vortexStr + inward * pullIn;
        }

        // 3. Point Attractor / Repulsor
        float attStr = p.attractor_params.w;
        if (abs(attStr) > 1e-4) {
            float3 toAtt = attractorPos - pos;
            float dist = length(toAtt);
            float3 dir = toAtt / max(dist, 0.05);
            acc += dir * (attStr / (0.35 + dist * dist * 0.45));
        }

        // Semi-implicit Euler + exponential drag
        vel += acc * dt;
        float drag = max(p.gravity_drag.w, 0.0);
        if (drag > 1e-4) {
            vel *= exp(-drag * dt);
        }
        pos += vel * dt;

        // 4. Analytic Ground Plane Bounce (sparks ricochet off the wet plaza floor!)
        bool hasGround = (flags & VFX_FLAG_GROUND_BOUNCE) != 0u;
        if (hasGround && !isLocal && pos.y < groundY && vel.y < 0.0) {
            pos.y = groundY + (groundY - pos.y) * 0.25;
            vel.y = -vel.y * p.render_misc.x;
            vel.x *= 0.80;
            vel.z *= 0.80;
        }
    }

    p.pos_age              = float4(pos, age);
    p.vel_life             = float4(vel, life);
    p.size_rot.y          += p.size_rot.z * dt;
    p.curl_ground.w        = groundY;
    p.vortex_origin.xyz    = vortexOrigin;
    p.attractor_params.xyz = attractorPos;
    pool[idx] = p;

    // Compact live index into indirect draw queue:
    // - AlphaBlend: record `(idx, depthBucket)` & increment 256-bucket histogram for back-to-front sort.
    // - Additive: commutative, emit directly into `alive_add_bda`.
    uint blend = (flags >> 8u) & 0xFu;
    VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
    if (blend == VFX_BLEND_ALPHA) {
        float3 worldRel = isLocal ? (vortexOrigin + quatRotate(p.orient_quat, pos)) : pos;
        float dist = length(worldRel);
        // Logarithmic range [0.25 m .. 256.0 m] -> bucket 0 (farthest) .. 255 (nearest)
        float normLog = saturate(log2(clamp(dist, 0.25, 256.0) * 4.0) * 0.1);
        uint bucket = (VFX_ALPHA_DEPTH_BUCKETS - 1u)
                    - min(uint(normLog * float(VFX_ALPHA_DEPTH_BUCKETS - 1u) + 0.5),
                          VFX_ALPHA_DEPTH_BUCKETS - 1u);
        uint dst;
        InterlockedAdd(hdr->draw_alpha.instance_count, 1u, dst);
        VfxAlphaBuckets* buckets = (VfxAlphaBuckets*)pc.alpha_buckets_bda;
        InterlockedAdd(buckets->counts[bucket], 1u);
        ((uint2*)pc.alive_alpha_unsorted_bda)[dst] = uint2(idx, bucket);
    } else {
        uint dst;
        InterlockedAdd(hdr->draw_additive.instance_count, 1u, dst);
        ((uint*)pc.alive_add_bda)[dst] = idx;
    }
}

groupshared uint s_alpha_scan[VFX_ALPHA_DEPTH_BUCKETS];

// 1-workgroup 256-thread exclusive prefix sum converting depth histogram counts -> scatter offsets.
[shader("compute")]
[numthreads(256, 1, 1)]
void cs_alpha_prefix(uint tid : SV_GroupIndex) {
    VfxAlphaBuckets* buckets = (VfxAlphaBuckets*)pc.alpha_buckets_bda;
    uint count = buckets->counts[tid];
    s_alpha_scan[tid] = count;
    GroupMemoryBarrierWithGroupSync();

    [unroll] for (uint offset = 1u; offset < VFX_ALPHA_DEPTH_BUCKETS; offset <<= 1u) {
        uint addVal = (tid >= offset) ? s_alpha_scan[tid - offset] : 0u;
        GroupMemoryBarrierWithGroupSync();
        s_alpha_scan[tid] += addVal;
        GroupMemoryBarrierWithGroupSync();
    }

    buckets->offsets[tid] = s_alpha_scan[tid] - count;

    if (tid == 0u) {
        VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
        uint alphaCount = hdr->draw_alpha.instance_count;
        hdr->alpha_scatter_dispatch[0] = (alphaCount + 63u) / 64u;
        hdr->alpha_scatter_dispatch[1] = 1u;
        hdr->alpha_scatter_dispatch[2] = 1u;
        hdr->alpha_scatter_dispatch[3] = 0u;
    }
}

// Indirect O(N) scatter writing back-to-front depth-sorted particle indices into `alive_alpha_bda`.
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_alpha_scatter(uint3 id : SV_DispatchThreadID) {
    VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
    uint total = hdr->draw_alpha.instance_count;
    if (id.x >= total) return;

    uint2 item = ((uint2*)pc.alive_alpha_unsorted_bda)[id.x];
    uint bucket = min(item.y, VFX_ALPHA_DEPTH_BUCKETS - 1u);
    VfxAlphaBuckets* buckets = (VfxAlphaBuckets*)pc.alpha_buckets_bda;
    uint dst;
    InterlockedAdd(buckets->offsets[bucket], 1u, dst);
    ((uint*)pc.alive_alpha_bda)[dst] = item.x;
}
