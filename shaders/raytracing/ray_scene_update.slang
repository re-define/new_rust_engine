// Persistent `GpuOnly` RayScene Dirty-Slot Patch, Clear, Deterministic TLAS Compaction (KHR Refit),
// and 128m Spatial Partitioned TLAS (`VK_NV_partitioned_acceleration_structure`) Emission.
//
// - `cs_patch_slots`: scatters ONLY dirty static/wind/dynamic 80-byte `RayPatch`es into
//   persistent `GpuOnly` `tlas_buf` and `bindings_buf`.
// - `cs_clear_slots`: zeroes `blas = 0` for departing static/dynamic slots.
// - `cs_compact_tlas`: packs `[0..dyn_count)` + `[static_base..static_base+static_count)` into
//   `compact_tlas_buf` for KHR TLAS build/refit fallback while resolving indirect `.ndag` static
//   3-tier CLOD and deformed MegaGeometry BLAS handles on GPU.
// - `cs_ptlas_emit`: emits 104-byte `PtlasWriteInstance` records + `PtlasIndirectCommand` for
//   either full build or $O(\text{dirty slots})$ incremental 128m spatial partition PTLAS updates!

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

// Matches `VkPartitionedAccelerationStructureWriteInstanceDataNV` (104 B).
struct PtlasWriteInstance {
    float transform[12];
    float explicit_aabb[6];
    uint instance_id;
    uint instance_mask;
    uint sbt_offset;
    uint instance_flags;
    uint instance_index;
    uint partition_index;
    uint64_t blas;
};

// Matches `VkBuildPartitionedAccelerationStructureIndirectCommandNV` (24 B).
struct PtlasIndirectCommand {
    uint op_type;
    uint arg_count;
    uint64_t arg_start_address;
    uint64_t arg_stride_bytes;
};

uint64_t resolveIndirectBlas(
    RayInstance inst,
    uint64_t asset_blas_table_bda,
    uint64_t deform_blas_table_bda,
    uint clod_tier_count,
    float cam_x,
    float cam_y,
    float cam_z
) {
    if ((inst.blas & 0x8000000000000000ull) != 0ull) {
        if (asset_blas_table_bda == 0ull) return 0ull;
        uint aid = uint(inst.blas & 0x7FFFFFFFull);
        uint tiers = max(clod_tier_count, 1u);
        uint tier = 0u;
        if (tiers >= 3u) {
            float dx = inst.transform[3] - cam_x;
            float dy = inst.transform[7] - cam_y;
            float dz = inst.transform[11] - cam_z;
            float d2 = dx * dx + dy * dy + dz * dz;
            // Near < 35 m -> Tier 0 (finest), Mid 35..100 m -> Tier 1, Far >= 100 m -> Tier 2.
            tier = (d2 < 1225.0) ? 0u : ((d2 < 10000.0) ? 1u : 2u);
        }
        uint64_t* tbl = (uint64_t*)asset_blas_table_bda;
        uint base = aid * tiers;
        uint64_t resolved = tbl[base + tier];
        if (resolved == 0ull && tier != 0u) {
            resolved = tbl[base];
        }
        return resolved;
    }
    if ((inst.blas & 0x4000000000000000ull) != 0ull) {
        if (deform_blas_table_bda == 0ull) return 0ull;
        uint pose_slot = uint(inst.blas & 0x3FFFFFFFull);
        return ((uint64_t*)deform_blas_table_bda)[pose_slot];
    }
    return inst.blas;
}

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
    inst.blas = resolveIndirectBlas(
        inst,
        pc_compact.asset_blas_table_bda,
        pc_compact.deform_blas_table_bda,
        pc_compact.clod_tier_count,
        pc_compact.cam_x,
        pc_compact.cam_y,
        pc_compact.cam_z
    );
    ((RayInstance*)pc_compact.dst_tlas_bda)[i] = inst;
}

struct PtlasEmitPush {
    uint64_t src_tlas_bda;
    uint64_t dst_writes_bda;
    uint64_t dst_cmds_bda;
    uint64_t bindings_bda;
    uint64_t asset_blas_table_bda;
    uint64_t deform_blas_table_bda;
    uint64_t dirty_static_slots_bda; // 0ull => full static scan; non-zero => incremental dirty list
    uint dyn_emit_count;
    uint static_emit_count;
    uint static_base;
    uint ptlas_dyn_cap;
    uint partition_mask;
    uint partition_shift;
    uint max_slots;
    uint motion_len;
    uint clod_tier_count;
    float cam_x;
    float cam_y;
    float cam_z;
    uint _pad0;
    uint _pad1;
};

[[vk::push_constant]] ConstantBuffer<PtlasEmitPush> pc_ptlas;

[shader("compute")]
[numthreads(64, 1, 1)]
void cs_ptlas_emit(uint3 tid : SV_DispatchThreadID) {
    uint i = tid.x;
    uint total = pc_ptlas.dyn_emit_count + pc_ptlas.static_emit_count;
    if (i == 0u) {
        ((uint2*)pc_ptlas.bindings_bda)[0] = uint2(pc_ptlas.max_slots, pc_ptlas.motion_len);
        PtlasIndirectCommand cmd;
        cmd.op_type = 0u; // VK_PARTITIONED_ACCELERATION_STRUCTURE_OP_TYPE_WRITE_INSTANCE_NV
        cmd.arg_count = total;
        cmd.arg_start_address = pc_ptlas.dst_writes_bda;
        cmd.arg_stride_bytes = 104ull;
        ((PtlasIndirectCommand*)pc_ptlas.dst_cmds_bda)[0] = cmd;
        ((uint*)(pc_ptlas.dst_cmds_bda + 24ull))[0] = (total > 0u) ? 1u : 0u;
    }
    if (i >= total) return;

    uint src_slot;
    uint ptlas_idx;
    bool is_dynamic = (i < pc_ptlas.dyn_emit_count);
    if (is_dynamic) {
        src_slot = i;
        ptlas_idx = i;
    } else {
        uint s_i = i - pc_ptlas.dyn_emit_count;
        src_slot = (pc_ptlas.dirty_static_slots_bda != 0ull)
            ? ((uint*)pc_ptlas.dirty_static_slots_bda)[s_i]
            : (pc_ptlas.static_base + s_i);
        ptlas_idx = pc_ptlas.ptlas_dyn_cap + (src_slot - pc_ptlas.static_base);
    }

    RayInstance inst = ((RayInstance*)pc_ptlas.src_tlas_bda)[src_slot];
    uint64_t blas = resolveIndirectBlas(
        inst,
        pc_ptlas.asset_blas_table_bda,
        pc_ptlas.deform_blas_table_bda,
        pc_ptlas.clod_tier_count,
        pc_ptlas.cam_x,
        pc_ptlas.cam_y,
        pc_ptlas.cam_z
    );

    uint part_idx = 0xFFFFFFFFu; // PTLAS_PARTITION_GLOBAL
    if (!is_dynamic) {
        int cx = int(floor(inst.transform[3] / 128.0));
        int cz = int(floor(inst.transform[11] / 128.0));
        uint px = uint(cx) & pc_ptlas.partition_mask;
        uint pz = uint(cz) & pc_ptlas.partition_mask;
        part_idx = (pz << pc_ptlas.partition_shift) | px;
    }

    PtlasWriteInstance w;
    [unroll] for (uint k = 0u; k < 12u; ++k) {
        w.transform[k] = inst.transform[k];
    }
    [unroll] for (uint k = 0u; k < 6u; ++k) {
        w.explicit_aabb[k] = 0.0;
    }
    w.instance_id = src_slot;
    w.instance_mask = inst.id_and_mask >> 24u;
    w.sbt_offset = inst.flags & 0x00FFFFFFu;
    w.instance_flags = inst.flags >> 24u;
    w.instance_index = ptlas_idx;
    w.partition_index = part_idx;
    w.blas = blas;
    ((PtlasWriteInstance*)pc_ptlas.dst_writes_bda)[i] = w;
}
