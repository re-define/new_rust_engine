//! Shader ABI shared by the main and disocclusion systems.
use bytemuck::{Pod, Zeroable};

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct ScatterPush {
    pub(super) patches_bda: u64,
    pub(super) instances_bda: u64,
    pub(super) patch_count: u32,
    pub(super) max_instances: u32,
}
const _: () = assert!(std::mem::size_of::<ScatterPush>() == 24);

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
const _: () = assert!(std::mem::size_of::<CullPush>() == 88);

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
const _: () = assert!(std::mem::size_of::<HiZPush>() == 80);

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
const _: () = assert!(std::mem::size_of::<GeometryPush>() == 72);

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
const _: () = assert!(std::mem::size_of::<ClusterInstPush>() == 96);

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
const _: () = assert!(std::mem::size_of::<ClusterBvhPush>() == 104);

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
const _: () = assert!(std::mem::size_of::<ClusterOccPush>() == 128);

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(super) struct DepthPrefixPush {
    pub(super) depth_buckets_bda: u64,
    pub(super) base_block: u32,
    pub(super) _pad0: u32,
}
const _: () = assert!(std::mem::size_of::<DepthPrefixPush>() == 16);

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
const _: () = assert!(std::mem::size_of::<DepthScatterPush>() == 48);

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
const _: () = assert!(std::mem::size_of::<ClusterMeshPush>() == 72);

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
const _: () = assert!(std::mem::size_of::<BrickMeshPush>() == 56);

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
const _: () = assert!(std::mem::size_of::<SoftRasterPush>() == 56);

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
const _: () = assert!(std::mem::size_of::<ClusterTessPush>() == 88);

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
const _: () = assert!(std::mem::size_of::<PatchSplitPush>() == 112);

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
const _: () = assert!(std::mem::size_of::<PatchRastPush>() == 96);
