// UE6 Niagara GPU Compute Simulator (`cs_reset`, `cs_clear_indirect`, `cs_spawn`,
// `cs_finalize_sim_args`, `cs_simulate`, `cs_alpha_prefix`, `cs_alpha_scatter`).
// Runs on AsyncCompute with 64-byte particles, persistent 1024-slot emitter constant table,
// and Ping-Pong alive indirect dispatch (zero full-pool 65K scans when idle/light)!
import core.common;
#include "effects/niagara_common.slang"
#include "core/noise.slang"

struct NiagaraSimPush {
    uint64_t particles_bda;
    uint64_t state_bda;
    uint64_t emitter_table_bda;
    uint64_t frame_emitters_bda;
    uint64_t spawns_bda;
    uint64_t alive_in_bda;
    uint64_t alive_out_bda;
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

void resetVfxFrameIndirect(VfxStateHeader* hdr) {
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
    hdr->sim_dispatch[0] = 0u;
    hdr->sim_dispatch[1] = 1u;
    hdr->sim_dispatch[2] = 1u;
    hdr->sim_dispatch[3] = 0u;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_reset(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
        hdr->ring_cursor = 0u;
        hdr->alive_in_count = 0u;
        hdr->alive_out_count = 0u;
        hdr->pad0 = 0u;
        resetVfxFrameIndirect(hdr);
    }
    if (id.x < VFX_PERSISTENT_EMITTERS) {
        GpuVfxEmitterDesc zeroEm = (GpuVfxEmitterDesc)0;
        ((GpuVfxEmitterDesc*)pc.emitter_table_bda)[id.x] = zeroEm;
    }
    if (id.x >= VFX_MAX_PARTICLES) return;
    GpuVfxParticle* pool = (GpuVfxParticle*)pc.particles_bda;
    pool[id.x].pos_age = float4(0.0, 0.0, 0.0, -1.0);
}

// Single 256-thread workgroup (`[1, 1, 1]`):
// 1. Swaps Ping-Pong survivor count into `alive_in_count`, clears indirect draw counters & 256 depth buckets.
// 2. Shifts all 1024 persistent emitter slots' LWC camera-relative coordinates by `pc.cam_shift`.
// 3. Synchronizes, then scatters this frame's fresh `frame_emitters` into their persistent slots.
[shader("compute")]
[numthreads(256, 1, 1)]
void cs_clear_indirect(uint tid : SV_GroupIndex) {
    static_assert(sizeof(GpuVfxEmitterDesc) == 256u, "GpuVfxEmitterDesc must be 16 x uint4");
    static_assert((VFX_ALPHA_DEPTH_BUCKETS & 3u) == 0u, "VFX_ALPHA_DEPTH_BUCKETS must be a multiple of 4");

    if (tid == 0u) {
        VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
        hdr->alive_in_count = min(hdr->alive_out_count, VFX_MAX_PARTICLES);
        hdr->alive_out_count = 0u;
        resetVfxFrameIndirect(hdr);
    }

    // Vectorized 128-bit clear of `counts[0..256]` (64 x uint4); `offsets[0..256]` is
    // unconditionally overwritten by `cs_alpha_prefix` before any reader accesses it.
    if (tid < (VFX_ALPHA_DEPTH_BUCKETS / 4u)) {
        ((uint4*)pc.alpha_buckets_bda)[tid] = uint4(0u);
    }

    GpuVfxEmitterDesc* table = (GpuVfxEmitterDesc*)pc.emitter_table_bda;
    if (any(pc.cam_shift != 0.0)) {
        // In-place field-only LWC shift (touches only modified fields, zero 256B struct RMW/spills).
        for (uint k = 0u; k < 4u; ++k) {
            uint slot = tid + k * 256u;
            float4 originScale = table[slot].origin_scale;
            originScale.xyz += pc.cam_shift;
            table[slot].origin_scale = originScale;

            table[slot].curl_ground.w = table[slot].curl_ground.w + pc.cam_shift.y;

            if ((table[slot].render_flags.w & 2u) == 0u) {
                float4 attrPos = table[slot].attractor_pos_strength;
                attrPos.xyz += pc.cam_shift;
                table[slot].attractor_pos_strength = attrPos;
            }
        }
        // Only synchronize when LWC shift actually wrote `table` and `frame_emitters` will overwrite slots.
        if (pc.emitter_count > 0u) {
            AllMemoryBarrierWithGroupSync();
        }
    }

    if (pc.emitter_count > 0u) {
        if (WaveGetLaneCount() >= 16u) {
            // Cooperative 16-lane-per-emitter uint4 scatter: 100% coalesced 128-bit reads & writes.
            // `pad0` lives at byte offset 224 (`vecIdx == 14`) in `GpuVfxEmitterDesc`.
            uint4* srcVecs = (uint4*)pc.frame_emitters_bda;
            uint4* dstVecs = (uint4*)pc.emitter_table_bda;
            uint emSub = tid >> 4u;
            uint vecIdx = tid & 15u;
            uint slotLane = (WaveGetLaneIndex() & ~15u) + 14u;
            for (uint baseEm = 0u; baseEm < pc.emitter_count; baseEm += 16u) {
                uint emIdx = baseEm + emSub;
                if (emIdx < pc.emitter_count) {
                    uint4 v = srcVecs[emIdx * 16u + vecIdx];
                    uint dstSlot = WaveReadLaneAt(v.x, slotLane) & VFX_EMITTER_SLOT_MASK;
                    dstVecs[dstSlot * 16u + vecIdx] = v;
                }
            }
        } else if (tid < pc.emitter_count) {
            GpuVfxEmitterDesc fresh = ((GpuVfxEmitterDesc*)pc.frame_emitters_bda)[tid];
            uint dstSlot = asuint(fresh.pad0.x) & VFX_EMITTER_SLOT_MASK;
            table[dstSlot] = fresh;
        }
    }
}

// One workgroup per spawn batch; loops if count > 64.
// Writes compact 64-byte particles and appends newly alive indices to `alive_in_bda`.
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_spawn(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    if (group.x >= pc.spawn_count) return;
    GpuVfxSpawnBatch b = ((GpuVfxSpawnBatch*)pc.spawns_bda)[group.x];
    uint emSlot = b.header.x & VFX_EMITTER_SLOT_MASK;
    uint count = b.header.y;
    if (count == 0u) return;

    GpuVfxEmitterDesc em = ((GpuVfxEmitterDesc*)pc.emitter_table_bda)[emSlot];
    GpuVfxParticle* pool = (GpuVfxParticle*)pc.particles_bda;
    VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
    uint* aliveIn = (uint*)pc.alive_in_bda;

    uint baseSeed = asuint(b.tint_seed.w) ^ (group.x * 2654435761u);
    uint shapeKind = b.header.z;
    uint velKind = b.header.w;
    bool isLocal = (em.render_flags.w & 2u) != 0u;
    bool isStateless = (em.render_flags.w & 4u) != 0u;

    for (uint i = lane; i < count; i += 64u) {
        uint waveCnt = WaveActiveCountBits(true);
        uint wavePref = WavePrefixCountBits(true);
        uint ringBase = 0u;
        if (WaveIsFirstLane()) InterlockedAdd(hdr->ring_cursor, waveCnt, ringBase);
        uint slot = (WaveReadLaneFirst(ringBase) + wavePref) & (VFX_MAX_PARTICLES - 1u);

        uint s = isStateless
            ? mixBits(baseSeed ^ (i * 2246822519u))
            : mixBits(baseSeed ^ (i * 2246822519u) ^ (slot * 3266489917u));
        float3 localOff = float3(0.0);

        if (shapeKind == 1u) {
            float3 d = randomUnitDir(s);
            float rad = b.shape_a.w * (b.shape_b.w > 0.5 ? 1.0 : pow(vfxRand01(s), 0.3333));
            localOff = d * rad;
        } else if (shapeKind == 2u) {
            float ang = vfxRand01(s) * 6.2831853;
            float r = b.shape_a.w + (vfxRand01(s) * 2.0 - 1.0) * b.shape_b.w;
            float y = (vfxRand01(s) * 2.0 - 1.0) * b.shape_b.w * 0.35;
            float3 ringPt = float3(cos(ang) * r, y, sin(ang) * r);
            localOff = isLocal ? ringPt : quatRotate(em.rotation, ringPt);
        } else if (shapeKind == 3u) {
            float h = vfxRand01(s);
            float ang = vfxRand01(s) * 6.2831853;
            float r = sqrt(vfxRand01(s)) * b.shape_a.w * h;
            float3 conePt = float3(cos(ang) * r, h * b.shape_a.y, sin(ang) * r);
            localOff = isLocal ? conePt : quatRotate(em.rotation, conePt);
        } else if (shapeKind == 4u) {
            float3 u = float3(vfxRand01(s), vfxRand01(s), vfxRand01(s)) * 2.0 - 1.0;
            localOff = isLocal ? (u * b.shape_a.xyz) : quatRotate(em.rotation, u * b.shape_a.xyz);
        } else if (shapeKind == 5u) {
            localOff = lerp(b.shape_b.xyz, b.shape_a.xyz, vfxRand01(s));
        }

        float3 pos = isLocal ? localOff : (em.origin_scale.xyz + localOff);
        float speed = lerp(b.speed_life.x, b.speed_life.y, vfxRand01(s));
        float3 vel = float3(0.0);

        if (velKind == 0u) {
            float3 radial = length(localOff) > 1e-4 ? normalize(localOff) : randomUnitDir(s);
            vel = radial * speed;
        } else if (velKind == 1u || velKind == 2u) {
            vel = sampleConeDir(b.vel_dir_spread.xyz, b.vel_dir_spread.w, s) * speed;
        } else if (velKind == 3u) {
            float3 axis = normalize(length(b.vel_dir_spread.xyz) > 1e-4 ? b.vel_dir_spread.xyz : float3(0, 1, 0));
            float3 tang = cross(axis, localOff);
            tang = length(tang) > 1e-4 ? normalize(tang) : randomUnitDir(s);
            vel = tang * speed + axis * b.vel_dir_spread.w;
        }

        float life = max(0.04, lerp(b.speed_life.z, b.speed_life.w, vfxRand01(s)));
        float size = max(0.005, lerp(b.size_rot.x, b.size_rot.y, vfxRand01(s)));
        float rotSpeed = lerp(b.size_rot.z, b.size_rot.w, vfxRand01(s));
        float initAngle = (em.render_flags.z == VFX_ALIGN_EMITTER) ? 0.0 : (vfxRand01(s) * 6.2831853);

        bool wasAlive = pool[slot].pos_age.w >= 0.0;
        if (!wasAlive) {
            uint addCnt = WaveActiveCountBits(true);
            uint addPref = WavePrefixCountBits(true);
            uint addBase = 0u;
            if (WaveIsFirstLane()) InterlockedAdd(hdr->alive_in_count, addCnt, addBase);
            uint dst = WaveReadLaneFirst(addBase) + addPref;
            if (dst >= VFX_MAX_PARTICLES) {
                // Do not mark `pool[slot]` alive without inserting into `aliveIn` (avoids zombie slots).
                continue;
            }
            aliveIn[dst] = slot;
        }

        GpuVfxParticle p;
        p.pos_age  = float4(pos, 0.0001);
        p.vel_life = float4(vel, life);
        p.size_rot = float4(size, initAngle, rotSpeed, 0.0);
        uint packedMeta = (emSlot & VFX_EMITTER_SLOT_MASK)
                        | ((em.render_flags.w & 0x7u) << 16u)
                        | VFX_FLAG_NEW_SPAWN;
        p.meta     = uint4(
            packedMeta,
            s,
            packHalf2(b.tint_seed.xy),
            packHalf2(float2(b.tint_seed.z, 1.0))
        );
        pool[slot] = p;
    }
}

// 1-thread compute pass computing indirect workgroup count for `cs_simulate` from `alive_in_count`.
[shader("compute")]
[numthreads(1, 1, 1)]
void cs_finalize_sim_args(uint3 id : SV_DispatchThreadID) {
    VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
    uint live = min(hdr->alive_in_count, VFX_MAX_PARTICLES);
    hdr->alive_in_count = live;
    hdr->sim_dispatch[0] = (live + 63u) / 64u;
    hdr->sim_dispatch[1] = 1u;
    hdr->sim_dispatch[2] = 1u;
    hdr->sim_dispatch[3] = 0u;
}

// Indirect-dispatched simulator touching ONLY currently alive particles in `alive_in_bda`!
// Reads immutable force/render curves from `emitter_table[emitter_slot]`, integrates, compacts
// survivors into `alive_out_bda`, and emits indirect draw / 256-bucket alpha depth-sort indices.
[shader("compute")]
[numthreads(64, 1, 1)]
void cs_simulate(uint3 id : SV_DispatchThreadID) {
    VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
    uint liveCount = hdr->alive_in_count;
    if (id.x >= liveCount) return;

    uint idx = ((uint*)pc.alive_in_bda)[id.x];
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

    uint emSlot = p.meta.x & VFX_EMITTER_SLOT_MASK;
    GpuVfxEmitterDesc em = ((GpuVfxEmitterDesc*)pc.emitter_table_bda)[emSlot];
    bool hasGround   = (p.meta.x & VFX_FLAG_GROUND_BOUNCE) != 0u;
    bool isLocal     = (p.meta.x & VFX_FLAG_LOCAL_SPACE) != 0u;
    bool isStateless = (p.meta.x & VFX_FLAG_STATELESS) != 0u;
    bool isNewSpawn  = (p.meta.x & VFX_FLAG_NEW_SPAWN) != 0u;
    p.meta.x &= ~VFX_FLAG_NEW_SPAWN;

    // Newly spawned world-space particles already use current-frame camera-relative emitter origin.
    float3 pos = (isLocal || isNewSpawn) ? p.pos_age.xyz : (p.pos_age.xyz + pc.cam_shift);
    float3 vortexOrigin = em.origin_scale.xyz;
    float3 attractorPos = em.attractor_pos_strength.xyz;
    float  groundY = em.curl_ground.w;

    float3 vel = p.vel_life.xyz;
    float3 acc = em.gravity_drag.xyz;

    if (isStateless) {
        pos += vel * dt + acc * (0.5 * dt * dt);
        vel += acc * dt;
        float drag = max(em.gravity_drag.w, 0.0);
        if (drag > 1e-4) {
            vel *= exp(-drag * dt);
        }
    } else {
        if (em.curl_ground.x > 1e-4) {
            float3 np = pos * em.curl_ground.y + float3(0.0, pc.time_s * em.curl_ground.z, pc.time_s * 0.37);
            acc += curlNoise3(np) * em.curl_ground.x;
        }

        float vortexStr = em.vortex_axis_strength.w;
        if (abs(vortexStr) > 1e-4) {
            float3 axisRaw = em.vortex_axis_strength.xyz;
            float axisLen = length(axisRaw);
            float3 axis = axisLen > 1e-4 ? (axisRaw / axisLen) : float3(0.0, 1.0, 0.0);
            float3 toP = isLocal ? pos : (pos - vortexOrigin);
            float3 radial = toP - axis * dot(toP, axis);
            float r = max(length(radial), 0.15);
            float3 radialDir = radial / r;
            float3 tang = cross(axis, radialDir);
            acc += tang * vortexStr - radialDir * em.extra.x;
        }

        float attStr = em.attractor_pos_strength.w;
        if (abs(attStr) > 1e-4) {
            float3 toAtt = attractorPos - pos;
            float dist = length(toAtt);
            float3 dir = toAtt / max(dist, 0.05);
            float softRadius = max(em.extra.y, 0.15);
            acc += dir * (attStr / (softRadius * softRadius + dist * dist * 0.45));
        }

        vel += acc * dt;
        float drag = max(em.gravity_drag.w, 0.0);
        if (drag > 1e-4) {
            vel *= exp(-drag * dt);
        }
        pos += vel * dt;

        if (hasGround && !isLocal && pos.y < groundY && vel.y < 0.0) {
            pos.y = groundY + (groundY - pos.y) * 0.25;
            vel.y = -vel.y * em.bounce_render.x;
            vel.x *= 0.80;
            vel.z *= 0.80;
        }
    }

    p.pos_age     = float4(pos, age);
    p.vel_life    = float4(vel, life);
    p.size_rot.y += p.size_rot.z * dt;
    pool[idx] = p;

    // Emit surviving slot into Ping-Pong output list (wave-coalesced atomics!).
    uint outCnt = WaveActiveCountBits(true);
    uint outPref = WavePrefixCountBits(true);
    uint outBase = 0u;
    if (WaveIsFirstLane()) InterlockedAdd(hdr->alive_out_count, outCnt, outBase);
    uint outIdx = WaveReadLaneFirst(outBase) + outPref;
    if (outIdx < VFX_MAX_PARTICLES) {
        ((uint*)pc.alive_out_bda)[outIdx] = idx;
    }

    // Emit into render indirect draw list (wave-coalesced counters + depth buckets)
    uint blend = em.render_flags.y & 0xFu;
    if (blend == VFX_BLEND_ALPHA) {
        float3 worldRel = isLocal ? (vortexOrigin + quatRotate(em.rotation, pos)) : pos;
        float dist = length(worldRel);
        float normLog = saturate(log2(clamp(dist, 0.25, 256.0) * 4.0) * 0.1);
        uint bucket = (VFX_ALPHA_DEPTH_BUCKETS - 1u)
                    - min(uint(normLog * float(VFX_ALPHA_DEPTH_BUCKETS - 1u) + 0.5),
                          VFX_ALPHA_DEPTH_BUCKETS - 1u);
        uint aCnt = WaveActiveCountBits(true);
        uint aPref = WavePrefixCountBits(true);
        uint aBase = 0u;
        if (WaveIsFirstLane()) InterlockedAdd(hdr->draw_alpha.instance_count, aCnt, aBase);
        uint dst = WaveReadLaneFirst(aBase) + aPref;
        if (dst < VFX_MAX_PARTICLES) {
            VfxAlphaBuckets* buckets = (VfxAlphaBuckets*)pc.alpha_buckets_bda;
            if (WaveActiveAllEqual(bucket)) {
                uint bCnt = WaveActiveCountBits(true);
                if (WaveIsFirstLane()) InterlockedAdd(buckets->counts[bucket], bCnt);
            } else {
                InterlockedAdd(buckets->counts[bucket], 1u);
            }
            ((uint2*)pc.alive_alpha_unsorted_bda)[dst] = uint2(idx, bucket);
        }
    } else {
        uint addCnt = WaveActiveCountBits(true);
        uint addPref = WavePrefixCountBits(true);
        uint addBase = 0u;
        if (WaveIsFirstLane()) InterlockedAdd(hdr->draw_additive.instance_count, addCnt, addBase);
        uint dst = WaveReadLaneFirst(addBase) + addPref;
        if (dst < VFX_MAX_PARTICLES) {
            ((uint*)pc.alive_add_bda)[dst] = idx;
        }
    }
}

groupshared uint s_alpha_wave[32];

// 1-workgroup 256-thread subgroup exclusive prefix sum (1 barrier instead of 16!).
[shader("compute")]
[numthreads(256, 1, 1)]
void cs_alpha_prefix(uint tid : SV_GroupIndex) {
    VfxAlphaBuckets* buckets = (VfxAlphaBuckets*)pc.alpha_buckets_bda;
    uint count = buckets->counts[tid];
    uint excl = WavePrefixSum(count);
    uint waveSize = WaveGetLaneCount();
    uint waveIdx = tid / waveSize;
    if (WaveGetLaneIndex() == waveSize - 1u) {
        s_alpha_wave[waveIdx] = excl + count;
    }
    GroupMemoryBarrierWithGroupSync();

    uint carry = 0u;
    for (uint w = 0u; w < waveIdx; ++w) carry += s_alpha_wave[w];
    buckets->offsets[tid] = excl + carry;

    if (tid == 0u) {
        VfxStateHeader* hdr = (VfxStateHeader*)pc.state_bda;
        uint alphaCount = min(hdr->draw_alpha.instance_count, VFX_MAX_PARTICLES);
        hdr->draw_alpha.instance_count = alphaCount;
        hdr->draw_additive.instance_count = min(hdr->draw_additive.instance_count, VFX_MAX_PARTICLES);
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
    uint total = min(hdr->draw_alpha.instance_count, VFX_MAX_PARTICLES);
    if (id.x >= total) return;

    uint2 item = ((uint2*)pc.alive_alpha_unsorted_bda)[id.x];
    uint bucket = min(item.y, VFX_ALPHA_DEPTH_BUCKETS - 1u);
    VfxAlphaBuckets* buckets = (VfxAlphaBuckets*)pc.alpha_buckets_bda;
    uint dst;
    InterlockedAdd(buckets->offsets[bucket], 1u, dst);
    if (dst < VFX_MAX_PARTICLES) {
        ((uint*)pc.alive_alpha_bda)[dst] = item.x;
    }
}
