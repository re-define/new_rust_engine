// Remap cached light-space pages and generate indirect clear/resolve work.
// Static depth survives while the projection and caster signature match.
// Dynamic pages are composed with the static layer after rasterization.
import core.common;

struct VsmAllocPush {
    uint64_t vsm_frame_bda;
    uint64_t vsm_wanted_bda;       // uint[10]
    uint64_t vsm_dynamic_mask_bda; // uint[10] mask followed by uint2[320] signatures
    uint64_t vsm_tags_bda;         // int4[256] tags followed by uint2[256] signatures
    uint64_t vsm_mapping_bda;      // uint[320] entries followed by resident/static/dynamic bitsets
    uint64_t vsm_dirty_bda;        // uint2[256] = (vid | (slice_flags << 16), phys_slot)
    uint64_t vsm_args_bda;         // uint[4] = DispatchIndirect (16, 16, work, 0)
    uint64_t stats_bda;            // feedback counters
};

[[vk::push_constant]] ConstantBuffer<VsmAllocPush> pc;

// Requests are ranked coarse-to-fine, but both the free-slot assignments
// and the dirty list must stay in ascending virtual page order.
static const uint SLOT_WORDS = VSM_POOL_CAPACITY / 32u;
groupshared uint sEntry[VSM_TOTAL_PAGES];
groupshared uint sRequest[VSM_MASK_WORDS];
groupshared uint sUpdate[VSM_MASK_WORDS];
groupshared uint sFootprint[3u * VSM_MASK_WORDS];
groupshared uint sNew[VSM_MASK_WORDS];
groupshared uint sReserved[SLOT_WORDS];
groupshared uint sFree[VSM_POOL_CAPACITY];
groupshared uint2 sBase[VSM_MASK_WORDS];

// Only a word straddling a budget boundary needs the bit walk.
uint firstPages(uint bits, uint budget) {
    if (budget >= countbits(bits)) return bits;
    uint tail = bits;
    for (uint i = 0u; i < budget; ++i) tail &= tail - 1u;
    return bits ^ tail;
}

void admitPages(uint cap, uint budget, uint* stats) {
    uint requested = 0u;
    uint admitted = 0u;
    uint work = 0u;
    for (uint w = 0u; w < VSM_MASK_WORDS; ++w) {
        uint wanted = sRequest[w];
        uint dirty = sUpdate[w];
        // Reaching the redraw limit must not evict clean cache hits.
        uint eligible = (wanted & ~dirty) | firstPages(dirty, budget - work);
        uint keep = firstPages(eligible, cap - admitted);
        sRequest[w] = keep;
        requested += countbits(wanted);
        admitted += countbits(keep);
        work += countbits(keep & dirty);
    }
    stats[FB_VSM_REQUESTED] = requested;
    stats[FB_VSM_ADMITTED] = admitted;
    stats[FB_VSM_DIRTY] = work;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_main(uint lane : SV_GroupIndex) {
    GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
    uint* wanted = (uint*)pc.vsm_wanted_bda;
    uint* dyn_mask = (uint*)pc.vsm_dynamic_mask_bda;
    int4* tags = (int4*)pc.vsm_tags_bda;
    uint2* cached = (uint2*)(pc.vsm_tags_bda + uint64_t(VSM_POOL_CAPACITY * 16u));
    uint2* signatures = (uint2*)(pc.vsm_dynamic_mask_bda + uint64_t(VSM_MASK_WORDS * 4u));
    uint* mapping = (uint*)pc.vsm_mapping_bda;
    uint2* dirty = (uint2*)pc.vsm_dirty_bda;
    uint* args = (uint*)pc.vsm_args_bda;
    uint* stats = (uint*)pc.stats_bda;

    uint n = f.limits.x;
    uint cap = min(f.limits.z, VSM_POOL_CAPACITY);
    uint area = n * n;
    uint total = VSM_LEVELS * area;
    for (uint id = lane; id < total; id += 64u) sEntry[id] = VSM_WRITE_STATIC;
    if (lane < VSM_MASK_WORDS) {
        sRequest[lane] = 0u;
        sUpdate[lane] = 0u;
        sNew[lane] = 0u;
    }
    if (lane < SLOT_WORDS) sReserved[lane] = 0u;
    if (lane < 3u * VSM_MASK_WORDS) sFootprint[lane] = 0u;
    GroupMemoryBarrierWithGroupSync();

    // Match old pages and compare signatures in parallel before any tag
    // or cached signature can be overwritten by a different virtual page.
    for (uint s = lane; s < cap; s += 64u) {
        int4 tag = tags[s];
        if (tag.z <= 0 || tag.z > int(VSM_LEVELS)) continue;
        uint level = uint(tag.z - 1);
        uint id = vsmPageId(f, tag.xy, level);
        if (id >= total) continue;
        if ((wanted[id >> 5u] & (1u << (id & 31u))) == 0u) continue;
        bool valid = tag.w == f.levels[level].w && all(cached[s] == signatures[id]);
        sEntry[id] = (s + 1u) | (valid ? 0u : VSM_WRITE_STATIC);
    }
    AllMemoryBarrierWithGroupSync();

    // One lane per local page. Reversing only the level component preserves
    // the original ordering even if a level ends in the middle of a word.
    if (lane < area) {
        for (uint l = 0u; l < VSM_LEVELS; ++l) {
            uint id = l * area + lane;
            uint bit = 1u << (id & 31u);
            if ((wanted[id >> 5u] & bit) == 0u) continue;
            uint index = (VSM_LEVELS - 1u - l) * area + lane;
            uint k = 1u << (index & 31u);
            InterlockedOr(sRequest[index >> 5u], k);
            bool dynamic = pc.vsm_dynamic_mask_bda != 0 && (dyn_mask[id >> 5u] & bit) != 0u;
            if (dynamic) sEntry[id] |= VSM_DYNAMIC | VSM_WRITE_DYNAMIC;
            if ((sEntry[id] >> 17u) != 0u) InterlockedOr(sUpdate[index >> 5u], k);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (lane == 0u) admitPages(cap, f.limits.w, stats);
    GroupMemoryBarrierWithGroupSync();

    if (lane < area) {
        for (uint l = 0u; l < VSM_LEVELS; ++l) {
            uint id = l * area + lane;
            uint index = (VSM_LEVELS - 1u - l) * area + lane;
            if ((sRequest[index >> 5u] & (1u << (index & 31u))) == 0u) {
                sEntry[id] = 0u;
                continue;
            }
            uint w = id >> 5u;
            uint bit = 1u << (id & 31u);
            uint entry = sEntry[id];
            uint old = entry & 0xffffu;
            if (old == 0u) InterlockedOr(sNew[w], bit);
            else InterlockedOr(sReserved[(old - 1u) >> 5u], 1u << ((old - 1u) & 31u));
            InterlockedOr(sFootprint[w], bit);
            if ((entry & VSM_WRITE_STATIC) != 0u) InterlockedOr(sFootprint[w + VSM_MASK_WORDS], bit);
            if ((entry & VSM_WRITE_DYNAMIC) != 0u) InterlockedOr(sFootprint[w + 2u * VSM_MASK_WORDS], bit);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    // Rank unused slots in increasing order. The admission cap guarantees
    // all allocated ranks are below cap, even for a partial last word.
    if (lane < SLOT_WORDS) {
        uint rank = 0u;
        for (uint w = 0u; w < lane; ++w) rank += countbits(~sReserved[w]);
        for (uint bits = ~sReserved[lane]; bits != 0u; bits &= bits - 1u) {
            sFree[rank++] = lane * 32u + firstbitlow(bits);
        }
    }
    if (lane < 3u * VSM_MASK_WORDS) mapping[VSM_TOTAL_PAGES + lane] = sFootprint[lane];
    if (lane == 0u) {
        uint2 base = 0u;
        uint hits = 0u;
        for (uint w = 0u; w < VSM_MASK_WORDS; ++w) {
            uint fixedDirty = sFootprint[w + VSM_MASK_WORDS];
            uint eitherDirty = fixedDirty | sFootprint[w + 2u * VSM_MASK_WORDS];
            hits += countbits(sFootprint[w] & ~fixedDirty);
            sBase[w] = base;
            base += uint2(countbits(sNew[w]), countbits(eitherDirty));
        }
        args[0] = VSM_PAGE_TEXELS / 8u;
        args[1] = VSM_PAGE_TEXELS / 8u;
        args[2] = base.y;
        args[3] = 0u;
        stats[FB_VSM_CACHE_HITS] = hits;
    }
    GroupMemoryBarrierWithGroupSync();

    // Publish exactly one mapping per page; no separate global clear races
    // with an admitted page's final mapping.
    for (uint id = lane; id < total; id += 64u) {
        uint entry = sEntry[id];
        uint sf = entry >> 17u;
        if (sf != 0u) {
            uint w = id >> 5u;
            uint before = (1u << (id & 31u)) - 1u;
            uint2 base = sBase[w];
            if ((entry & 0xffffu) == 0u) {
                uint rank = base.x + countbits(sNew[w] & before);
                entry |= sFree[rank] + 1u;
            }
            uint slot = (entry & 0xffffu) - 1u;
            uint level = id / area;
            int2 abs_xy = f.levels[level].xy + int2(int(id % n), int((id / n) % n));
            tags[slot] = int4(abs_xy, int(level + 1u), f.levels[level].w);
            if ((entry & VSM_WRITE_STATIC) != 0u) cached[slot] = signatures[id];
            uint eitherDirty = sFootprint[w + VSM_MASK_WORDS] | sFootprint[w + 2u * VSM_MASK_WORDS];
            uint work = base.y + countbits(eitherDirty & before);
            dirty[work] = uint2(id | (sf << 16u), slot);
        }
        mapping[id] = entry;
    }
}
