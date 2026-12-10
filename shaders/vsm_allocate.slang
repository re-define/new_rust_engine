// Virtual Shadow Map (VSM) Dual-Slice Static/Dynamic Physical Page Allocator (`vsm_allocate.slang`).
// Ported from UE5 `VSMStaticCaching`:
// - Static Slice 0 (`y in [0..2048)`): preserved across frames whenever `(abs_xy, level, sun_hash)` matches!
// - Dynamic Slice 1 (`y in [2048..4096)`): ONLY populated for virtual pages marked dirty by `vsm_invalidate.slang`!
// - Writes exact `VkDispatchIndirectCommand(16, 16, work)` into `vsm_args_bda` so `VsmPopulateDirtyPagesPass`
//   dispatches ZERO wasted workgroups when static pages hit cache!
import common;

struct VsmAllocPush {
    uint64_t vsm_frame_bda;
    uint64_t vsm_wanted_bda;       // uint[10]
    uint64_t vsm_dynamic_mask_bda; // uint[10] from `vsm_invalidate.slang`
    uint64_t vsm_tags_bda;         // int4[256] persistent across frames!
    uint64_t vsm_mapping_bda;      // uint[320] (bits 0..15: slot+1, bit 16: has_dynamic_slice!)
    uint64_t vsm_dirty_bda;        // uint2[256] = (vid | (slice_flags << 16), phys_slot)
    uint64_t vsm_args_bda;         // uint[4] = DispatchIndirect (16, 16, work, 0)
    uint64_t stats_bda;            // uint[32]
};

[[vk::push_constant]] ConstantBuffer<VsmAllocPush> pc;

groupshared uint sOldSlot[VSM_TOTAL_PAGES];
groupshared uint sSliceFlags[VSM_TOTAL_PAGES]; // bit 0: update static slice 0, bit 1: update dynamic slice 1
groupshared uint sUsed[VSM_POOL_CAPACITY];

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint lane : SV_GroupIndex) {
    GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
    uint* wanted = (uint*)pc.vsm_wanted_bda;
    uint* dyn_mask = (uint*)pc.vsm_dynamic_mask_bda;
    int4* tags = (int4*)pc.vsm_tags_bda;
    uint* mapping = (uint*)pc.vsm_mapping_bda;
    uint2* dirty = (uint2*)pc.vsm_dirty_bda;
    uint* args = (uint*)pc.vsm_args_bda;
    uint* stats = (uint*)pc.stats_bda;

    uint n = f.limits.x;
    uint cap = min(f.limits.z, VSM_POOL_CAPACITY);
    uint total = VSM_LEVELS * n * n;

    for (uint i = lane; i < total; i += 64u) {
        sOldSlot[i] = 0u;
        sSliceFlags[i] = 0u;
        mapping[i] = 0u;
    }
    for (uint s = lane; s < cap; s += 64u) {
        sUsed[s] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    // Reverse-map persistent physical pool tags -> current frame virtual page IDs
    for (uint s = lane; s < cap; s += 64u) {
        int4 tag = tags[s];
        if (tag.z <= 0 || tag.z > int(VSM_LEVELS)) continue;
        uint l = uint(tag.z - 1);
        uint vid = vsmPageId(f, tag.xy, l);
        if (vid < total) {
            sOldSlot[vid] = s + 1u;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (lane != 0u) return;

    uint admitted = 0u;
    uint updates = 0u;
    uint hits = 0u;
    uint requested = 0u;

    // Prioritize coarser clipmap levels first so large footprints never miss, then fill finest detail!
    for (uint j = 0u; j < total; ++j) {
        uint level = VSM_LEVELS - 1u - (j / (n * n));
        uint id = level * (n * n) + (j % (n * n));
        uint word_idx = id / 32u;
        uint bit_mask = 1u << (id % 32u);
        if ((wanted[word_idx] & bit_mask) == 0u) continue;
        requested++;

        uint old = sOldSlot[id];
        bool static_valid = (old != 0u) && (tags[old - 1u].w == f.levels[level].w);
        bool has_dyn = (pc.vsm_dynamic_mask_bda != 0) && ((dyn_mask[word_idx] & bit_mask) != 0u);

        if (admitted >= cap) {
            continue;
        }

        uint needed_slices = (static_valid ? 0u : 1u) | (has_dyn ? 2u : 0u);
        if (needed_slices != 0u && updates >= f.limits.w) {
            // Never unmap an already-resident static page when update budget is saturated (zero holes!)
            if (old != 0u) {
                admitted++;
                sUsed[old - 1u] = 1u;
                mapping[id] = old; // Fall back safely to pristine Static Slice 0!
                hits++;
            }
            continue;
        }

        admitted++;
        if (old != 0u) sUsed[old - 1u] = 1u;
        if (needed_slices == 0u) {
            // 100% STATIC CACHE HIT -> ZERO GPU work!
            mapping[id] = old;
            hits++;
        } else {
            if (static_valid) hits++; // Static layer survived; only dynamic slice updates!
            sSliceFlags[id] = needed_slices;
            updates++;
        }
    }

    uint work = 0u;
    uint cursor = 0u;
    for (uint id = 0u; id < total; ++id) {
        uint sf = sSliceFlags[id];
        if (sf != 0u) {
            uint slot = sOldSlot[id];
            if (slot == 0u) {
                while (cursor < cap && sUsed[cursor] != 0u) cursor++;
                if (cursor >= cap) break;
                sUsed[cursor] = 1u;
                slot = cursor + 1u;
            }
            uint l = id / (n * n);
            int2 abs_xy = f.levels[l].xy + int2(int(id % n), int((id / n) % n));
            tags[slot - 1u] = int4(abs_xy, int(l + 1u), f.levels[l].w);
            uint dyn_bit = ((sf & 2u) != 0u) ? 0x10000u : 0u;
            mapping[id] = slot | dyn_bit;
            dirty[work++] = uint2(id | (sf << 16u), slot - 1u);
        }
    }

    // Exact DispatchIndirect dimensions for `vsm_populate.slang`: `(16, 16, work)`!
    args[0] = VSM_PAGE_TEXELS / 8u;
    args[1] = VSM_PAGE_TEXELS / 8u;
    args[2] = work;
    args[3] = 0u;

    stats[6] = requested;
    stats[7] = hits;
    stats[8] = work;
    stats[9] = admitted;
}
