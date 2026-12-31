//! Shader ABI shared by the main and disocclusion systems.
use crate::pipelines::shaders;
use bytemuck::{Pod, Zeroable};
use engine_render_core::assert_push_abi;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ScatterPush {
    pub(super) patches_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) patch_count: u32,
    pub(super) max_instances: u32,
}
assert_push_abi!(ScatterPush => shaders::GPU_SCENE_SCATTER_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct CullPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) indirect_main_bda: u64,
    pub(super) visible_main_bda: u64,
    pub(super) hiz_bda: u64,
    pub(super) deferred_occ_bda: u64,
    pub(super) stats_bda: u64,
    pub(super) draw_groups_bda: u64,
    pub(super) dyn_count: u32,
    pub(super) hiz_width: u32,
    pub(super) hiz_height: u32,
    pub(super) hiz_footer_offset: u32,
    pub(super) pass_mode: u32,
    pub(super) static_low: u32,
}
assert_push_abi!(CullPush => shaders::CULL_FRUSTUM_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct HiZPush {
    pub(super) hiz_bda: u64,
    pub(super) camera_bda: u64,
    pub(super) vis64_bda: u64,
    pub(super) src_width: u32,
    pub(super) src_height: u32,
    pub(super) src_offset: u32,
    pub(super) footer_offset: u32,
    pub(super) mode: u32,
    pub(super) nearest_offset: u32,
    pub(super) mip_count: u32,
    pub(super) write_footer: u32,
    pub(super) dst_offsets: [u32; 5],
    pub(super) _pad: u32,
}
assert_push_abi!(HiZPush => shaders::HIZ_BUILD_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct GeometryPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) materials_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) visible_indices_bda: u64,
    pub(super) vis64_bda: u64,
    pub(super) vt_table_bda: u64,
    pub(super) base_instance: u32,
    pub(super) pass_bit: u32,
    pub(super) visible_stride: u32,
    pub(super) pad: u32,
}
assert_push_abi!(GeometryPush =>
    shaders::GEOMETRY_VIS_VERT_PUSH_BYTES,
    shaders::GEOMETRY_VIS_FRAG_PUSH_BYTES,
    shaders::GEOMETRY_VIS_NO_VM_FRAG_PUSH_BYTES,
    shaders::GEOMETRY_VIS_OPAQUE_FRAG_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ClusterInstPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) bvh_nodes_0_bda: u64,
    pub(super) out_candidates_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) dag_indices_bda: u64,
    pub(super) deferred_bda: u64,
    pub(super) hiz_bda: u64,
    pub(super) instance_count: u32,
    pub(super) max_bvh_nodes: u32,
    pub(super) max_candidates: u32,
    pub(super) hiz_width: u32,
    pub(super) hiz_height: u32,
    pub(super) hiz_footer_offset: u32,
}
assert_push_abi!(ClusterInstPush => shaders::CLUSTER_INSTANCES_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ClusterBvhPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) in_nodes_bda: u64,
    pub(super) out_nodes_bda: u64,
    pub(super) out_candidates_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) hiz_bda: u64,
    pub(super) deferred_nodes_bda: u64,
    pub(super) in_args_word: u32,
    pub(super) out_args_word: u32,
    pub(super) max_out_nodes: u32,
    pub(super) max_candidates: u32,
    pub(super) hiz_width: u32,
    pub(super) hiz_height: u32,
    pub(super) hiz_footer_offset: u32,
    pub(super) pass_mode: u32,
}
assert_push_abi!(ClusterBvhPush => shaders::CLUSTER_BVH_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ClusterOccPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) in_candidates_bda: u64,
    pub(super) out_deferred_bda: u64,
    pub(super) out_vis_tri_bda: u64,
    pub(super) out_soft_tri_bda: u64,
    pub(super) out_vis_brick_bda: u64,
    pub(super) out_soft_brick_bda: u64,
    pub(super) hiz_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) depth_buckets_bda: u64,
    pub(super) materials_bda: u64,
    pub(super) hiz_width: u32,
    pub(super) hiz_height: u32,
    pub(super) hiz_footer_offset: u32,
    pub(super) max_ranges: u32,
    pub(super) max_vis_brick: u32,
    pub(super) pass_and_soft_cap: u32,
}
assert_push_abi!(ClusterOccPush => shaders::CLUSTER_OCCLUSION_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct DepthPrefixPush {
    pub(super) depth_buckets_bda: u64,
    pub(super) base_block: u32,
    pub(super) _pad0: u32,
}
assert_push_abi!(DepthPrefixPush => shaders::BRICK_DEPTH_PREFIX_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct DepthScatterPush {
    pub(super) in_unsorted_bda: u64,
    pub(super) out_sorted_bda: u64,
    pub(super) depth_buckets_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) count_word_idx: u32,
    pub(super) bucket_block: u32,
    pub(super) max_items: u32,
    pub(super) _pad0: u32,
}
assert_push_abi!(DepthScatterPush => shaders::BRICK_DEPTH_SCATTER_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ClusterMeshPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) materials_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) visible_clusters_bda: u64,
    pub(super) vis64_bda: u64,
    pub(super) vt_table_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) count_word_idx: u32,
    pub(super) pass_bit: u32,
}
assert_push_abi!(ClusterMeshPush =>
    shaders::CLUSTER_MESH_MESH_PUSH_BYTES,
    shaders::CLUSTER_OPAQUE_MESH_PUSH_BYTES,
    shaders::VIS_TRI_FRAG_PUSH_BYTES,
    shaders::VIS_TRI_NO_VM_FRAG_PUSH_BYTES,
    shaders::VIS_TRI_AUDIT_FRAG_PUSH_BYTES,
    shaders::VIS_OPAQUE_FRAG_PUSH_BYTES,
    shaders::VIS_OPAQUE_AUDIT_FRAG_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct BrickMeshPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) visible_bricks_bda: u64,
    pub(super) vis64_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) count_word_idx: u32,
    pub(super) pass_bit: u32,
}
assert_push_abi!(BrickMeshPush =>
    shaders::BRICK_MESH_MESH_PUSH_BYTES,
    shaders::BRICK_FRAG_FRAG_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct SoftRasterPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) jobs_bda: u64,
    pub(super) vis64_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) count_word_idx: u32,
    pub(super) pass_bit: u32,
}
assert_push_abi!(SoftRasterPush =>
    shaders::CLUSTER_SOFT_RAST_COMP_PUSH_BYTES,
    shaders::CLUSTER_SOFT_RAST_AUDIT_COMP_PUSH_BYTES,
    shaders::BRICK_SOFT_RAST_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ClusterTessPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) materials_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) vt_table_bda: u64,
    pub(super) soft_tri_jobs_bda: u64,
    pub(super) split_queue_bda: u64,
    pub(super) vis64_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) count_word_idx: u32,
    pub(super) pass_bit: u32,
    pub(super) max_split_patches: u32,
    pub(super) _pad0: u32,
}
assert_push_abi!(ClusterTessPush => shaders::CLUSTER_TESS_RAST_COMP_PUSH_BYTES);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct PatchSplitPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) materials_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) soft_tri_p1_bda: u64,
    pub(super) soft_tri_p2_bda: u64,
    pub(super) split_queue_bda: u64,
    pub(super) occluded_patches_bda: u64,
    pub(super) visible_patches_bda: u64,
    pub(super) hiz_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) hiz_width: u32,
    pub(super) hiz_height: u32,
    pub(super) hiz_footer_offset: u32,
    pub(super) level_pass_flags: u32,
    pub(super) max_split_patches: u32,
    pub(super) max_visible_patches: u32,
}
assert_push_abi!(PatchSplitPush =>
    shaders::TESS_SEED_OCCLUDED_COMP_PUSH_BYTES,
    shaders::TESS_INIT_SPLIT_ARGS_COMP_PUSH_BYTES,
    shaders::TESS_PATCH_SPLIT_COMP_PUSH_BYTES,
);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct PatchRastPush {
    pub(super) camera_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) materials_bda: u64,
    pub(super) skin_mats_bda: u64,
    pub(super) vt_table_bda: u64,
    pub(super) soft_tri_p1_bda: u64,
    pub(super) soft_tri_p2_bda: u64,
    pub(super) split_queue_bda: u64,
    pub(super) visible_patches_bda: u64,
    pub(super) vis64_bda: u64,
    pub(super) cluster_args_bda: u64,
    pub(super) count_word_idx: u32,
    pub(super) max_visible_patches: u32,
}
assert_push_abi!(PatchRastPush => shaders::TESS_PATCH_RASTERIZE_COMP_PUSH_BYTES);
