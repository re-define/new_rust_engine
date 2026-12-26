// Persistent `GpuOnly` RayScene Dirty-Slot Patch, Clear, and Deterministic TLAS Compaction.
//
// Eliminates per-frame CPU rebuild & ~4.15 MB PCIe upload of 50k+ static ray instances:
// - `cs_patch_slots`: scatters ONLY dirty static/wind/dynamic 80-byte `RayPatch`es into
//   persistent `GpuOnly` `tlas_buf` and `bindings_buf`.
// - `cs_clear_slots`: zeroes `blas = 0` for departing static/dynamic slots.
// - `cs_compact_tlas`: packs `[0..dyn_count)` and `[static_base..static_base+static_count)`
//   deterministically into contiguous `GpuOnly` `compact_tlas_buf` for hardware TLAS build/refit
//   while updating the 16-byte bindings header `(max_slots, motion_len)`.

struct RayInstance {
    float transform[12];
    uint id_and_mask;
    uint flags;
    uint64_t blas;
};

struct RayBinding {
    uint64_t batch;
    uint material;
    uint tint;
};

struct RayPatch {
    RayInstance inst;
    RayBinding bind;
};

struct PatchPush {
    uint64_t patches_bda;
    uint64_t tlas_bda;
    uint64_t bindings_bda;
    uint count;
    uint max_slots;
};

[[vk::push_constant]] ConstantBuffer<PatchPush> pc_patch;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_patch_slots(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i >= pc_patch.count) return;
    RayPatch p = ((RayPatch*)pc_patch.patches_bda)[i];
    uint slot = p.inst.id_and_mask & 0x00FFFFFFu;
    if (slot < pc_patch.max_slots) {
        ((RayInstance*)pc_patch.tlas_bda)[slot] = p.inst;
        ((RayBinding*)pc_patch.bindings_bda)[slot + 1u] = p.bind;
    }
}

struct ClearPush {
    uint64_t slots_bda;
    uint64_t tlas_bda;
    uint count;
    uint max_slots;
};

[[vk::push_constant]] ConstantBuffer<ClearPush> pc_clear;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_clear_slots(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i >= pc_clear.count) return;
    uint slot = ((uint*)pc_clear.slots_bda)[i];
    if (slot < pc_clear.max_slots) {
        ((RayInstance*)pc_clear.tlas_bda)[slot].blas = 0ull;
    }
}

struct CompactPush {
    uint64_t src_tlas_bda;
    uint64_t dst_tlas_bda;
    uint64_t bindings_bda;
    uint64_t asset_blas_table_bda;
    uint64_t deform_blas_table_bda;
    uint dyn_count;
    uint static_base;
    uint static_count;
    uint max_slots;
    uint motion_len;
    uint clod_tier_count;
    float cam_x;
    float cam_y;
    float cam_z;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<CompactPush> pc_compact;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_compact_tlas(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    if (i == 0u) {
        // Header word0 = max_slots (fixed table length), word1 = dynamic motion index count.
        ((uint2*)pc_compact.bindings_bda)[0] = uint2(pc_compact.max_slots, pc_compact.motion_len);
    }
    uint total = pc_compact.dyn_count + pc_compact.static_count;
    if (i >= total) return;
    uint src_slot = (i < pc_compact.dyn_count)
        ? i
        : (pc_compact.static_base + (i - pc_compact.dyn_count));
    RayInstance inst = ((RayInstance*)pc_compact.src_tlas_bda)[src_slot];
    // Indirect `.ndag` MegaGeometry BLAS resolution:
    //   bit 63: Static 3-tier distance CLOD Cluster-BLAS (`asset_blas_table`)
    //   bit 62: Unified Deformed MegaGeometry Cluster-BLAS (`deform_blas_table`)
    if ((inst.blas & 0x8000000000000000ull) != 0ull) {
        if (pc_compact.asset_blas_table_bda != 0ull) {
            uint aid = uint(inst.blas & 0x7FFFFFFFull);
            uint tiers = max(pc_compact.clod_tier_count, 1u);
            uint tier = 0u;
            if (tiers >= 3u) {
                float dx = inst.transform[3] - pc_compact.cam_x;
                float dy = inst.transform[7] - pc_compact.cam_y;
                float dz = inst.transform[11] - pc_compact.cam_z;
                float d2 = dx * dx + dy * dy + dz * dz;
                // Near < 35 m -> Tier 0 (finest), Mid 35..100 m -> Tier 1, Far >= 100 m -> Tier 2.
                tier = (d2 < 1225.0) ? 0u : ((d2 < 10000.0) ? 1u : 2u);
            }
            uint64_t* tbl = (uint64_t*)pc_compact.asset_blas_table_bda;
            uint base = aid * tiers;
            uint64_t resolved = tbl[base + tier];
            if (resolved == 0ull && tier != 0u) {
                resolved = tbl[base];
            }
            inst.blas = resolved;
        } else {
            inst.blas = 0ull;
        }
    } else if ((inst.blas & 0x4000000000000000ull) != 0ull) {
        if (pc_compact.deform_blas_table_bda != 0ull) {
            uint pose_slot = uint(inst.blas & 0x3FFFFFFFull);
            inst.blas = ((uint64_t*)pc_compact.deform_blas_table_bda)[pose_slot];
        } else {
            inst.blas = 0ull;
        }
    }
    ((RayInstance*)pc_compact.dst_tlas_bda)[i] = inst;
}
