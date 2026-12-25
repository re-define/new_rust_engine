//! UE6-modeled Nanite Tessellation GPU stages (`ClusterTessRast`, 6-level recursive `PatchSplit`,
//! and `PatchRasterize`) for both Main (Pass 1) and Disocclusion Recovery (Pass 2) phases.

use super::*;
use engine_render_core::RdgImageAccess;
use engine_render_core::layout::tess;

const SPLIT_NAMES_P1: [&str; tess::MAX_PATCH_SPLIT_LEVELS as usize] = [
    "TessPatchSplitP1_L0",
    "TessPatchSplitP1_L1",
    "TessPatchSplitP1_L2",
    "TessPatchSplitP1_L3",
    "TessPatchSplitP1_L4",
    "TessPatchSplitP1_L5",
];

const SPLIT_NAMES_P2: [&str; tess::MAX_PATCH_SPLIT_LEVELS as usize] = [
    "TessPatchSplitP2_L0",
    "TessPatchSplitP2_L1",
    "TessPatchSplitP2_L2",
    "TessPatchSplitP2_L3",
    "TessPatchSplitP2_L4",
    "TessPatchSplitP2_L5",
];

impl Geometry<'_> {
    /// Immediate Dice (`max(TessFactors) <= 8`) + `FClusterSplitTask` coarse patch seeding.
    /// In Recovery (Pass 2), first seeds `tess_split_queue_p2_buf` from Pass-1 HZB-occluded patches.
    pub(super) fn tess_clusters(&mut self, phase: Phase, frame_slot: usize) {
        let (fb, scene) = (self.fb, self.scene);
        let lists = phase.lists(fb);
        let split_queue: &GpuBuffer =
            phase.choose(&*fb.tess_split_queue_p1_buf, &*fb.tess_split_queue_p2_buf);
        let max_split_patches = phase.choose(
            tess::MAX_CANDIDATE_PATCHES_P1,
            tess::MAX_CANDIDATE_PATCHES_P2,
        );

        // Pass 2: Seed Pass-2 SplitWorkQueue from Pass-1 HZB-occluded patches before appending
        // newly-recovered Pass-2 clusters!
        if phase == Phase::Recovery {
            let seed_pc = PatchSplitPush {
                camera_bda: fb.camera_buf.device_address,
                instances_bda: scene.instances_gpu_buf.device_address,
                materials_bda: scene.material_table_buf.device_address,
                skin_mats_bda: fb.skins_gpu_buf.device_address,
                soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
                soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
                split_queue_bda: split_queue.device_address,
                occluded_patches_bda: fb.tess_occluded_patches_buf.device_address,
                visible_patches_bda: fb.tess_visible_patches_p2_buf.device_address,
                hiz_bda: scene.targets.hiz_pyramid_buf.device_address,
                cluster_args_bda: fb.cluster_args_buf.device_address,
                hiz_width: scene.targets.hiz_layout.mip0_width,
                hiz_height: scene.targets.hiz_layout.mip0_height,
                hiz_footer_offset: scene.targets.hiz_layout.footer_offset,
                level_pass_flags: 1 << 9,
                max_split_patches,
                max_visible_patches: tess::MAX_VISIBLE_PATCHES_P2,
            };
            self.emit(
                "TessSeedOccludedPatchesP2",
                self.pipes.tess_seed_occluded,
                seed_pc,
                Direct([128, 1, 1]),
                [
                    (&*fb.tess_occluded_patches_buf, ComputeStorageRead),
                    (split_queue, ComputeStorageWrite),
                    (&fb.cluster_args_buf, ComputeStorageReadWrite),
                ],
            );
        }

        let word = phase.choose(
            cluster_args::TESS_CLUSTER_PASS1,
            cluster_args::TESS_CLUSTER_PASS2,
        );
        let pc = ClusterTessPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            materials_bda: scene.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            vt_table_bda: scene.vt.table_bda(),
            soft_tri_jobs_bda: lists.soft_triangles.device_address,
            split_queue_bda: split_queue.device_address,
            vis64_bda: scene.targets.vis64_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: word + 3,
            pass_bit: phase.bit(),
            max_split_patches,
            _pad0: 0,
        };

        let mut images: Vec<RdgImageAccess> = Vec::new();
        let mut buffers = vec![
            (
                self.gpu.track_buffer(scene.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.material_table_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.tess_table.offsets_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu
                    .track_buffer(scene.tess_table.verts_and_indices_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(lists.soft_triangles.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(split_queue.handle),
                ComputeStorageReadWrite,
            ),
            (
                self.gpu.track_buffer(fb.cluster_args_buf.handle),
                ComputeStorageReadWrite,
            ),
            (
                self.gpu.track_buffer(scene.targets.vis64_buf.handle),
                ComputeAtomicOverlap,
            ),
        ];
        scene.rvt_read_accesses(
            frame_slot,
            self.gpu,
            &mut images,
            &mut buffers,
            ComputeStorageRead,
        );
        self.emit_raw(
            phase.choose("ClusterTessRastPass1", "ClusterTessRastPass2"),
            self.pipes.cluster_tess_rast,
            pc,
            Indirect(word),
            images,
            buffers,
        );
    }

    /// 6-level recursive UE6 `PatchSplit` with Nießner & Loop normal-cone `DisplaceBounds`,
    /// per-patch 5-plane frustum + Hi-Z occlusion culling, and Pass-1 `OccludedPatches` deferral.
    pub(super) fn tess_patch_split(&mut self, phase: Phase) {
        let (fb, scene) = (self.fb, self.scene);
        let t = &scene.targets;
        let layout = &t.hiz_layout;
        let split_queue: &GpuBuffer =
            phase.choose(&*fb.tess_split_queue_p1_buf, &*fb.tess_split_queue_p2_buf);
        let visible_patches: &GpuBuffer = phase.choose(
            &*fb.tess_visible_patches_p1_buf,
            &*fb.tess_visible_patches_p2_buf,
        );
        let max_split_patches = phase.choose(
            tess::MAX_CANDIDATE_PATCHES_P1,
            tess::MAX_CANDIDATE_PATCHES_P2,
        );
        let max_visible_patches = phase.choose(
            tess::MAX_VISIBLE_PATCHES_P1,
            tess::MAX_VISIBLE_PATCHES_P2,
        );
        let split_args_base = phase.choose(
            cluster_args::TESS_SPLIT_ARGS_P1,
            cluster_args::TESS_SPLIT_ARGS_P2,
        );

        let base_pc = PatchSplitPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            materials_bda: scene.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
            soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
            split_queue_bda: split_queue.device_address,
            occluded_patches_bda: fb.tess_occluded_patches_buf.device_address,
            visible_patches_bda: visible_patches.device_address,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
            level_pass_flags: phase.bit() << 9,
            max_split_patches,
            max_visible_patches,
        };

        self.emit(
            phase.choose("TessInitSplitArgsP1", "TessInitSplitArgsP2"),
            self.pipes.tess_init_split_args,
            base_pc,
            Direct([1, 1, 1]),
            [(&fb.cluster_args_buf, ComputeStorageReadWrite)],
        );

        let names = phase.choose(&SPLIT_NAMES_P1, &SPLIT_NAMES_P2);
        let levels = tess::MAX_PATCH_SPLIT_LEVELS;
        for level in 0..levels {
            let is_last = u32::from(level + 1 == levels);
            let mut pc = base_pc;
            pc.level_pass_flags = level | (is_last << 8) | (phase.bit() << 9);
            let args_word = split_args_base + level * tess::PATCH_SPLIT_ARG_COUNT;

            let mut accesses = vec![
                (&scene.instances_gpu_buf, ComputeStorageRead),
                (&scene.material_table_buf, ComputeStorageRead),
                (&fb.skins_gpu_buf, ComputeStorageRead),
                (&scene.tess_table.offsets_buf, ComputeStorageRead),
                (&scene.tess_table.verts_and_indices_buf, ComputeStorageRead),
                (&*fb.cluster_soft_tri_pass1_buf, ComputeStorageRead),
                (&t.hiz_pyramid_buf, ComputeStorageRead),
                (split_queue, ComputeStorageReadWrite),
                (visible_patches, ComputeStorageWrite),
                (&fb.cluster_args_buf, ComputeStorageReadWrite),
            ];
            if phase == Phase::Main {
                accesses.push((&*fb.tess_occluded_patches_buf, ComputeStorageWrite));
            } else {
                accesses.push((&*fb.cluster_soft_tri_pass2_buf, ComputeStorageRead));
            }

            self.emit(
                names[level as usize],
                self.pipes.tess_patch_split,
                pc,
                Indirect(args_word),
                accesses,
            );
        }
    }

    /// UE6 `PatchRasterize`: 1 workgroup (64 threads) per visible leaf patch from `VisiblePatches`.
    pub(super) fn tess_patch_rasterize(&mut self, phase: Phase, frame_slot: usize) {
        let (fb, scene) = (self.fb, self.scene);
        let split_queue: &GpuBuffer =
            phase.choose(&*fb.tess_split_queue_p1_buf, &*fb.tess_split_queue_p2_buf);
        let visible_patches: &GpuBuffer = phase.choose(
            &*fb.tess_visible_patches_p1_buf,
            &*fb.tess_visible_patches_p2_buf,
        );
        let word = phase.choose(
            cluster_args::TESS_VISIBLE_PATCHES_P1,
            cluster_args::TESS_VISIBLE_PATCHES_P2,
        );
        let max_visible_patches = phase.choose(
            tess::MAX_VISIBLE_PATCHES_P1,
            tess::MAX_VISIBLE_PATCHES_P2,
        );

        let pc = PatchRastPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.instances_gpu_buf.device_address,
            materials_bda: scene.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            vt_table_bda: scene.vt.table_bda(),
            soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
            soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
            split_queue_bda: split_queue.device_address,
            visible_patches_bda: visible_patches.device_address,
            vis64_bda: scene.targets.vis64_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: word + 3,
            max_visible_patches,
        };

        let mut images: Vec<RdgImageAccess> = Vec::new();
        let mut buffers = vec![
            (
                self.gpu.track_buffer(scene.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.material_table_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.tess_table.offsets_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu
                    .track_buffer(scene.tess_table.verts_and_indices_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.cluster_soft_tri_pass1_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(split_queue.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(visible_patches.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.cluster_args_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.targets.vis64_buf.handle),
                ComputeAtomicOverlap,
            ),
        ];
        if phase == Phase::Recovery {
            buffers.push((
                self.gpu.track_buffer(fb.cluster_soft_tri_pass2_buf.handle),
                ComputeStorageRead,
            ));
        }
        scene.rvt_read_accesses(
            frame_slot,
            self.gpu,
            &mut images,
            &mut buffers,
            ComputeStorageRead,
        );
        self.emit_raw(
            phase.choose("TessPatchRasterizePass1", "TessPatchRasterizePass2"),
            self.pipes.tess_patch_rasterize,
            pc,
            Indirect(word),
            images,
            buffers,
        );
    }
}
