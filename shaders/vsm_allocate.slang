// Virtual Shadow Map (VSM) Physical Page Pool Allocator & Cross-Frame Static Cache (`vsm_allocate.slang`).
// Matches persistent `tags[128]` against `wanted[10]` (320 virtual pages):
// - If a requested virtual page already resides in the physical pool with matching `(abs_xy, level, light_hash)`:
//   -> CACHE HIT! Zero re-population needed!
// - If missing or invalidated by sun movement / camera motion:
//   -> Allocates a free or evicted physical slot (up to `limits.w` dirty pages/frame), writes `mapping[vid]`
//      and appends `(vid, phys_slot)` into `dirty_bda[]` for `vsm_populate.slang`!
import common;

struct VsmAllocPush {
    uint64_t vsm_frame_bda;
    uint64_t vsm_wanted_bda;  // uint[10]
    uint64_t vsm_tags_bda;    // int4[128] persistent across frames!
    uint64_t vsm_mapping_bda; // uint[320] (0 = unmapped, slot+1 = mapped physical page!)
    uint64_t vsm_dirty_bda;   // uint2[128] = (virtual_page_id, phys_slot)
    uint64_t vsm_args_bda;    // uint[4] = DispatchIndirect (16, 16, dirty_count, 0)
    uint64_t stats_bda;       // uint[32]
};

[[vk::push_constant]] ConstantBuffer<VsmAllocPush> pc;

groupshared uint sOldSlot[VSM_TOTAL_PAGES];
groupshared uint sSelected[VSM_TOTAL_PAGES];
groupshared uint sUsed[VSM_POOL_CAPACITY];

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint lane : SV_GroupIndex) {
    GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
    uint* wanted = (uint*)pc.vsm_wanted_bda;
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
        sSelected[i] = 0u;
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
        if ((wanted[id / 32u] & (1u << (id % 32u))) == 0u) continue;
        requested++;

        uint old = sOldSlot[id];
        bool cache_valid = (old != 0u) && (tags[old - 1u].w == f.levels[level].w);
        if (admitted >= cap) {
            continue;
        }
        if (!cache_valid && updates >= f.limits.w) {
            // Never unmap an already-resident page when update budget is saturated (eliminates flashing holes!)
            if (old != 0u) {
                admitted++;
                sUsed[old - 1u] = 1u;
                mapping[id] = old;
                hits++;
            }
            continue;
        }
        admitted++;
        if (old != 0u) sUsed[old - 1u] = 1u;
        if (cache_valid) {
            mapping[id] = old;
            hits++;
        } else {
            sSelected[id] = 1u;
            updates++;
        }
    }

    uint work = 0u;
    uint cursor = 0u;
    for (uint id = 0u; id < total; ++id) {
        if (sSelected[id] != 0u) {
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
            mapping[id] = slot;
            dirty[work++] = uint2(id, slot - 1u);
        }
    }

    // DispatchIndirect dimensions for `vsm_populate.slang`: (128/8, 128/8, work)
    args[0] = VSM_PAGE_TEXELS / 8u;
    args[1] = VSM_PAGE_TEXELS / 8u;
    args[2] = work;
    args[3] = 0u;

    stats[6] = requested;
    stats[7] = hits;
    stats[8] = work;
    stats[9] = admitted;
}
